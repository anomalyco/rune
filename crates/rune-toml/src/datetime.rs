//! RFC 3339 date, time, UTC offset, and combined TOML datetime types.

use core::fmt;
use core::str::FromStr;

use crate::error::{TomlError, TomlErrorKind};
use crate::parser::TomlVersion;

/// Calendar date (`YYYY-MM-DD`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Date {
    /// Four-digit year (`0..=9999`).
    pub year: u16,
    /// Month (`1..=12`).
    pub month: u8,
    /// Day of month (`1..=days_in_month(year, month)`).
    pub day: u8,
}

/// Wall-clock time of day (`HH:MM:SS[.fffffffff]`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Time {
    /// Hour (`0..=23`).
    pub hour: u8,
    /// Minute (`0..=59`).
    pub minute: u8,
    /// Second (`0..=60`, allowing RFC 3339 leap seconds).
    pub second: u8,
    /// Fractional second in nanoseconds (`0..=999_999_999`).
    pub nanosecond: u32,
}

/// UTC offset attached to an offset date-time.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Offset {
    /// Trailing `Z` (or `z`) UTC indicator.
    Z,
    /// RFC 3339 `-00:00` offset (UTC instant with unknown local offset).
    UnknownUtc,
    /// Explicit numeric offset in signed minutes from UTC (`-1439..=1439`).
    Custom {
        /// Signed offset in minutes east of UTC.
        minutes: i16,
    },
}

/// TOML v1.0 date-time value covering all four RFC 3339 forms.
///
/// - Offset date-time: `date`, `time`, and `offset` are all `Some`.
/// - Local date-time: `date` and `time` are `Some`, `offset` is `None`.
/// - Local date: `date` is `Some`, `time` and `offset` are `None`.
/// - Local time: `time` is `Some`, `date` and `offset` are `None`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Datetime {
    /// Date component, if present.
    pub date: Option<Date>,
    /// Time component, if present.
    pub time: Option<Time>,
    /// UTC offset component, if present.
    pub offset: Option<Offset>,
}

impl Datetime {
    /// Returns `true` if this value is an offset date-time.
    #[inline]
    #[must_use]
    pub const fn is_offset_datetime(self) -> bool {
        self.date.is_some() && self.time.is_some() && self.offset.is_some()
    }

    /// Returns `true` if this value is a local date-time (no offset).
    #[inline]
    #[must_use]
    pub const fn is_local_datetime(self) -> bool {
        self.date.is_some() && self.time.is_some() && self.offset.is_none()
    }

    /// Returns `true` if this value is a local date only.
    #[inline]
    #[must_use]
    pub const fn is_local_date(self) -> bool {
        self.date.is_some() && self.time.is_none() && self.offset.is_none()
    }

    /// Returns `true` if this value is a local time only.
    #[inline]
    #[must_use]
    pub const fn is_local_time(self) -> bool {
        self.date.is_none() && self.time.is_some() && self.offset.is_none()
    }

    /// Returns `true` if this value matches one of the four valid RFC 3339 / TOML v1.0
    /// combinations with every component field in range.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        if let Some(d) = self.date {
            if d.year > 9999
                || d.month == 0
                || d.month > 12
                || d.day == 0
                || d.day > days_in_month(d.year, d.month)
            {
                return false;
            }
        }
        if let Some(t) = self.time {
            if t.hour > 23 || t.minute > 59 || t.second > 60 || t.nanosecond > 999_999_999 {
                return false;
            }
        }
        if let Some(Offset::Custom { minutes }) = self.offset {
            if minutes < -1439 || minutes > 1439 {
                return false;
            }
        }
        self.is_offset_datetime()
            || self.is_local_datetime()
            || self.is_local_date()
            || self.is_local_time()
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl fmt::Display for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}:{:02}", self.hour, self.minute, self.second)?;
        if self.nanosecond > 0 {
            let mut buf = [b'0'; 9];
            let mut rem = self.nanosecond;
            for slot in buf.iter_mut().rev() {
                *slot = b'0' + (rem % 10) as u8;
                rem /= 10;
            }
            let mut len = buf.len();
            while len > 0 && buf[len - 1] == b'0' {
                len -= 1;
            }
            if len > 0 {
                let frac = core::str::from_utf8(&buf[..len]).expect("ASCII digits");
                write!(f, ".{frac}")?;
            }
        }
        Ok(())
    }
}

impl fmt::Display for Offset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Z => f.write_str("Z"),
            Self::UnknownUtc => f.write_str("-00:00"),
            Self::Custom { minutes } => {
                let sign = if minutes < 0 { '-' } else { '+' };
                let abs = minutes.unsigned_abs();
                write!(f, "{sign}{:02}:{:02}", abs / 60, abs % 60)
            }
        }
    }
}

impl fmt::Display for Datetime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(date) = self.date {
            write!(f, "{date}")?;
            if self.time.is_some() {
                f.write_str("T")?;
            }
        }
        if let Some(time) = self.time {
            write!(f, "{time}")?;
        }
        if let Some(offset) = self.offset {
            write!(f, "{offset}")?;
        }
        Ok(())
    }
}

impl FromStr for Datetime {
    type Err = TomlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_datetime_with(s, TomlVersion::V1_1)
    }
}

const fn is_leap_year(year: u16) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

const fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn parse_u8_2(b: &[u8], i: usize) -> Option<u8> {
    let d0 = b.get(i)?.checked_sub(b'0')?;
    let d1 = b.get(i + 1)?.checked_sub(b'0')?;
    if d0 > 9 || d1 > 9 {
        return None;
    }
    Some(d0 * 10 + d1)
}

fn parse_u16_4(b: &[u8], i: usize) -> Option<u16> {
    let hi = u16::from(parse_u8_2(b, i)?);
    let lo = u16::from(parse_u8_2(b, i + 2)?);
    Some(hi * 100 + lo)
}

fn parse_date(b: &[u8]) -> Option<Date> {
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let year = parse_u16_4(b, 0)?;
    let month = parse_u8_2(b, 5)?;
    let day = parse_u8_2(b, 8)?;
    if month == 0 || month > 12 || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    Some(Date { year, month, day })
}

fn parse_time(b: &[u8], start: usize, allow_omitted_seconds: bool) -> Option<(Time, usize)> {
    if b.len() < start + 5 || b[start + 2] != b':' {
        return None;
    }
    let hour = parse_u8_2(b, start)?;
    let minute = parse_u8_2(b, start + 3)?;
    if hour > 23 || minute > 59 {
        return None;
    }
    let mut i = start + 5;
    let (second, nanosecond) = if b.get(i) == Some(&b':') {
        if b.len() < i + 3 {
            return None;
        }
        let second = parse_u8_2(b, i + 1)?;
        if second > 60 {
            return None;
        }
        i += 3;
        let mut nanosecond = 0u32;
        if i < b.len() && b[i] == b'.' {
            i += 1;
            let frac_start = i;
            let mut scale = 100_000_000u32;
            while i < b.len() && b[i].is_ascii_digit() {
                if scale > 0 {
                    nanosecond += u32::from(b[i] - b'0') * scale;
                    scale /= 10;
                }
                i += 1;
            }
            if i == frac_start {
                return None;
            }
        }
        (second, nanosecond)
    } else if allow_omitted_seconds {
        (0, 0)
    } else {
        return None;
    };
    Some((
        Time {
            hour,
            minute,
            second,
            nanosecond,
        },
        i,
    ))
}

fn parse_offset(b: &[u8], start: usize) -> Option<(Offset, usize)> {
    match *b.get(start)? {
        b'Z' | b'z' => Some((Offset::Z, start + 1)),
        sign @ (b'+' | b'-') => {
            if b.len() < start + 6 || b[start + 3] != b':' {
                return None;
            }
            let hour = parse_u8_2(b, start + 1)?;
            let minute = parse_u8_2(b, start + 4)?;
            if hour > 23 || minute > 59 {
                return None;
            }
            let total = i16::from(hour) * 60 + i16::from(minute);
            if sign == b'-' && total == 0 {
                return Some((Offset::UnknownUtc, start + 6));
            }
            let minutes = if sign == b'-' { -total } else { total };
            Some((Offset::Custom { minutes }, start + 6))
        }
        _ => None,
    }
}

/// Parses a single RFC 3339 / TOML date, time, or date-time literal.
pub(crate) fn parse_datetime_with(s: &str, version: TomlVersion) -> Result<Datetime, TomlError> {
    let allow_omitted_seconds = version.is_v1_1();
    let b = s.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_digit() && b[1].is_ascii_digit() && b[2] == b':' {
        let (time, end) = parse_time(b, 0, allow_omitted_seconds)
            .ok_or_else(|| TomlError::at(TomlErrorKind::InvalidDatetime, s, 0))?;
        if end != b.len() {
            return Err(TomlError::at(TomlErrorKind::InvalidDatetime, s, end));
        }
        return Ok(Datetime {
            date: None,
            time: Some(time),
            offset: None,
        });
    }
    let date = parse_date(b).ok_or_else(|| TomlError::at(TomlErrorKind::InvalidDatetime, s, 0))?;
    if b.len() == 10 {
        return Ok(Datetime {
            date: Some(date),
            time: None,
            offset: None,
        });
    }
    if !matches!(b[10], b'T' | b't' | b' ') {
        return Err(TomlError::at(TomlErrorKind::InvalidDatetime, s, 10));
    }
    let (time, after_time) = parse_time(b, 11, allow_omitted_seconds)
        .ok_or_else(|| TomlError::at(TomlErrorKind::InvalidDatetime, s, 11))?;
    if after_time == b.len() {
        return Ok(Datetime {
            date: Some(date),
            time: Some(time),
            offset: None,
        });
    }
    let (offset, after_off) = parse_offset(b, after_time)
        .ok_or_else(|| TomlError::at(TomlErrorKind::InvalidDatetime, s, after_time))?;
    if after_off != b.len() {
        return Err(TomlError::at(TomlErrorKind::InvalidDatetime, s, after_off));
    }
    Ok(Datetime {
        date: Some(date),
        time: Some(time),
        offset: Some(offset),
    })
}
