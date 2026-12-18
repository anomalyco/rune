//! Proleptic Gregorian civil calendar arithmetic and RFC 3339 parsing and formatting.
//!
//! Date conversions use Howard Hinnant's `days_from_civil` and `civil_from_days` algorithms,
//! giving exact, branch-minimal mapping between `(year, month, day)` and days since `1970-01-01`.

use core::error::Error;
use core::fmt;
use core::str::FromStr;
use core::time::Duration;

use crate::{SystemTime, UNIX_EPOCH};

const SECS_PER_DAY: i64 = 86_400;
const NANOS_PER_SEC: u32 = 1_000_000_000;
const MAX_OFFSET_SECS: i32 = 23 * 3_600 + 59 * 60;

/// Maximum byte length of an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SS.fffffffffZ`).
pub const MAX_RFC3339_UTC_LEN: usize = 30;

/// Maximum byte length of an RFC 3339 timestamp with an explicit offset
/// (`YYYY-MM-DDTHH:MM:SS.fffffffff+HH:MM`).
pub const MAX_RFC3339_LEN: usize = 35;

/// Fractional-second precision for RFC 3339 formatting.
///
/// Follows `chrono::SecondsFormat` while keeping [`SecondsFormat::Compact`] as the default to
/// match [`format_rfc3339`]. Fixed-width precisions ([`Secs`](Self::Secs),
/// [`Millis`](Self::Millis), [`Micros`](Self::Micros)) truncate finer nanosecond digits without
/// rounding up to the next unit or second (for example, `1969-12-31T23:59:59.999999999Z` formats
/// as `1969-12-31T23:59:59.999Z` with [`Millis`](Self::Millis)).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SecondsFormat {
    /// Omit fractional digits when `nanosecond == 0`; otherwise trim trailing fractional zeros.
    #[default]
    Compact,
    /// Emit whole seconds with no fractional part, truncating any sub-second nanoseconds.
    Secs,
    /// Emit exactly 3 fractional digits (`.sss`), truncating sub-millisecond nanoseconds.
    Millis,
    /// Emit exactly 6 fractional digits (`.ssssss`), truncating sub-microsecond nanoseconds.
    Micros,
    /// Emit all 9 fractional digits (`.sssssssss`).
    Nanos,
    /// Emit 0, 3, 6, or 9 fractional digits — the shortest multiple of 3 that preserves
    /// `nanosecond` exactly.
    AutoSi,
}

/// Error returned when parsing, validating, converting, or formatting a [`CivilDateTime`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CivilError {
    /// Input syntax does not match RFC 3339 (wrong length, separator, digit, or trailing bytes).
    InvalidFormat,
    /// Month or day is outside the proleptic Gregorian calendar (including non-leap February 29).
    InvalidDate,
    /// Hour, minute, second, or nanosecond is outside its valid range.
    InvalidTime,
    /// Offset is outside `-23:59..=+23:59`, or not a whole number of minutes when formatting.
    InvalidOffset,
    /// Year or epoch value falls outside the representable or RFC 3339 (`0000..=9999`) range.
    OutOfRange,
}

impl fmt::Display for CivilError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidFormat => "invalid RFC 3339 timestamp syntax",
            Self::InvalidDate => "calendar date is out of range",
            Self::InvalidTime => "time of day is out of range",
            Self::InvalidOffset => "UTC offset is out of range or not aligned to minutes",
            Self::OutOfRange => "timestamp is outside the representable range",
        };
        f.write_str(msg)
    }
}

impl Error for CivilError {}

/// A proleptic Gregorian date and time of day with an offset east of UTC.
///
/// Equality compares fields verbatim; to compare two timestamps as instants across differing
/// offsets, call [`CivilDateTime::to_unix_nanos`] or [`CivilDateTime::to_utc`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CivilDateTime {
    /// Proleptic Gregorian year (`0..=9999` for RFC 3339).
    pub year: i32,
    /// Month (`1..=12`).
    pub month: u8,
    /// Day of month (`1..=days_in_month(year, month)`).
    pub day: u8,
    /// Hour (`0..=23`).
    pub hour: u8,
    /// Minute (`0..=59`).
    pub minute: u8,
    /// Second (`0..=59`).
    pub second: u8,
    /// Fractional second in nanoseconds (`0..=999_999_999`).
    pub nanosecond: u32,
    /// Offset east of UTC in seconds (`-86_340..=86_340`, i.e. `-23:59..=+23:59`).
    pub offset_secs: i32,
}

impl CivilDateTime {
    /// Builds a validated UTC [`CivilDateTime`] with `nanosecond = 0` and `offset_secs = 0`.
    pub const fn new(
        year: i32,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
    ) -> Result<Self, CivilError> {
        let dt = Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            nanosecond: 0,
            offset_secs: 0,
        };
        match dt.validate() {
            Ok(()) => Ok(dt),
            Err(err) => Err(err),
        }
    }

    /// Returns a copy with `nanosecond` set after checking `nanosecond < 1_000_000_000`.
    pub const fn with_nanosecond(mut self, nanosecond: u32) -> Result<Self, CivilError> {
        if nanosecond >= NANOS_PER_SEC {
            return Err(CivilError::InvalidTime);
        }
        self.nanosecond = nanosecond;
        Ok(self)
    }

    /// Returns a copy with `offset_secs` set without shifting the local wall-clock fields.
    pub const fn with_offset_secs(mut self, offset_secs: i32) -> Result<Self, CivilError> {
        if let Err(err) = validate_offset(offset_secs) {
            return Err(err);
        }
        self.offset_secs = offset_secs;
        Ok(self)
    }

    /// Returns `true` when all date, time, nanosecond, and offset fields are valid.
    #[inline]
    pub const fn is_valid(&self) -> bool {
        self.validate().is_ok()
    }

    /// Checks that all calendar, time-of-day, nanosecond, and offset fields are valid.
    pub const fn validate(&self) -> Result<(), CivilError> {
        let max_day = days_in_month(self.year, self.month);
        if max_day == 0 || self.day == 0 || self.day > max_day {
            return Err(CivilError::InvalidDate);
        }
        if self.hour > 23
            || self.minute > 59
            || self.second > 59
            || self.nanosecond >= NANOS_PER_SEC
        {
            return Err(CivilError::InvalidTime);
        }
        validate_offset(self.offset_secs)
    }

    /// Converts signed Unix epoch seconds and `nanosecond` (`0..1_000_000_000`) into UTC.
    pub const fn from_unix_timestamp(secs: i64, nanosecond: u32) -> Result<Self, CivilError> {
        if nanosecond >= NANOS_PER_SEC {
            return Err(CivilError::InvalidTime);
        }
        let days = secs.div_euclid(SECS_PER_DAY);
        let sod = secs.rem_euclid(SECS_PER_DAY) as u32;
        let Some((year, month, day)) = checked_civil_from_days(days) else {
            return Err(CivilError::OutOfRange);
        };
        Ok(Self {
            year,
            month,
            day,
            hour: (sod / 3_600) as u8,
            minute: ((sod % 3_600) / 60) as u8,
            second: (sod % 60) as u8,
            nanosecond,
            offset_secs: 0,
        })
    }

    /// Converts signed Unix epoch seconds into a whole-second UTC [`CivilDateTime`].
    #[inline]
    pub const fn from_unix_secs(secs: i64) -> Result<Self, CivilError> {
        Self::from_unix_timestamp(secs, 0)
    }

    /// Converts signed Unix epoch milliseconds into UTC.
    #[inline]
    pub const fn from_unix_millis(millis: i64) -> Result<Self, CivilError> {
        let secs = millis.div_euclid(1_000);
        let nanos = (millis.rem_euclid(1_000) as u32) * 1_000_000;
        Self::from_unix_timestamp(secs, nanos)
    }

    /// Converts a [`SystemTime`] into UTC.
    pub fn from_system_time(time: SystemTime) -> Result<Self, CivilError> {
        match time.duration_since(UNIX_EPOCH) {
            Ok(after) => {
                let secs = i64::try_from(after.as_secs()).map_err(|_| CivilError::OutOfRange)?;
                Self::from_unix_timestamp(secs, after.subsec_nanos())
            }
            Err(err) => {
                let before = err.duration();
                let (secs_u64, nanos) = if before.subsec_nanos() == 0 {
                    (before.as_secs(), 0)
                } else {
                    let s = before.as_secs().checked_add(1).ok_or(CivilError::OutOfRange)?;
                    (s, NANOS_PER_SEC - before.subsec_nanos())
                };
                let secs =
                    i64::try_from(-(i128::from(secs_u64))).map_err(|_| CivilError::OutOfRange)?;
                Self::from_unix_timestamp(secs, nanos)
            }
        }
    }

    /// Returns whole signed seconds since `1970-01-01T00:00:00Z` after applying `offset_secs`.
    pub fn to_unix_secs(&self) -> Result<i64, CivilError> {
        self.validate()?;
        let days = i128::from(days_from_civil(self.year, self.month, self.day));
        let sod = i128::from(self.hour) * 3_600
            + i128::from(self.minute) * 60
            + i128::from(self.second);
        let total = days * i128::from(SECS_PER_DAY) + sod - i128::from(self.offset_secs);
        i64::try_from(total).map_err(|_| CivilError::OutOfRange)
    }

    /// Returns signed nanoseconds since `1970-01-01T00:00:00Z` after applying `offset_secs`.
    pub fn to_unix_nanos(&self) -> Result<i128, CivilError> {
        let secs = self.to_unix_secs()?;
        Ok(i128::from(secs) * i128::from(NANOS_PER_SEC) + i128::from(self.nanosecond))
    }

    /// Converts this timestamp into a [`SystemTime`], returning [`CivilError::OutOfRange`] if it
    /// cannot be represented on the current platform.
    ///
    /// Sub-second precision is limited to the platform's [`SystemTime`] resolution (for example,
    /// Windows `FILETIME` stores 100 ns ticks and truncates finer nanosecond fractions).
    pub fn to_system_time(&self) -> Result<SystemTime, CivilError> {
        let secs = self.to_unix_secs()?;
        let sys = if secs >= 0 {
            UNIX_EPOCH.checked_add(Duration::new(secs as u64, self.nanosecond))
        } else if self.nanosecond == 0 {
            UNIX_EPOCH.checked_sub(Duration::new(secs.unsigned_abs(), 0))
        } else {
            let before_secs = secs.unsigned_abs() - 1;
            let before_nanos = NANOS_PER_SEC - self.nanosecond;
            UNIX_EPOCH.checked_sub(Duration::new(before_secs, before_nanos))
        };
        sys.ok_or(CivilError::OutOfRange)
    }

    /// Returns the same instant normalized to UTC (`offset_secs == 0`).
    pub fn to_utc(&self) -> Result<Self, CivilError> {
        let secs = self.to_unix_secs()?;
        Self::from_unix_timestamp(secs, self.nanosecond)
    }

    /// Returns the same instant expressed at `offset_secs` east of UTC.
    pub fn to_offset(&self, offset_secs: i32) -> Result<Self, CivilError> {
        validate_offset(offset_secs)?;
        let utc_secs = self.to_unix_secs()?;
        let local_secs = utc_secs
            .checked_add(i64::from(offset_secs))
            .ok_or(CivilError::OutOfRange)?;
        let mut dt = Self::from_unix_timestamp(local_secs, self.nanosecond)?;
        dt.offset_secs = offset_secs;
        Ok(dt)
    }

    /// Parses a strict RFC 3339 timestamp.
    #[inline]
    pub fn parse_rfc3339(input: &str) -> Result<Self, CivilError> {
        parse_rfc3339(input)
    }

    /// Formats this timestamp as an RFC 3339 `String` (`Z` for zero offset, else `±HH:MM`) using
    /// compact fractional seconds ([`SecondsFormat::Compact`]).
    #[inline]
    pub fn format_rfc3339(&self) -> Result<String, CivilError> {
        format_rfc3339(*self)
    }

    /// Formats this timestamp as an RFC 3339 `String` (`Z` for zero offset, else `±HH:MM`) using
    /// the requested fractional-second precision.
    ///
    /// Excess fractional digits below `seconds` are truncated without rounding.
    #[inline]
    pub fn format_rfc3339_with(&self, seconds: SecondsFormat) -> Result<String, CivilError> {
        format_rfc3339_with(*self, seconds)
    }

    /// Formats this timestamp as RFC 3339 into a caller-supplied 35-byte stack buffer without
    /// allocating, using compact fractional seconds ([`SecondsFormat::Compact`]).
    #[inline]
    pub fn format_rfc3339_into<'a>(
        &self,
        buf: &'a mut [u8; MAX_RFC3339_LEN],
    ) -> Result<&'a str, CivilError> {
        format_rfc3339_into(*self, buf)
    }

    /// Formats this timestamp as RFC 3339 into a caller-supplied 35-byte stack buffer without
    /// allocating, using the requested fractional-second precision.
    ///
    /// Excess fractional digits below `seconds` are truncated without rounding.
    #[inline]
    pub fn format_rfc3339_into_with<'a>(
        &self,
        buf: &'a mut [u8; MAX_RFC3339_LEN],
        seconds: SecondsFormat,
    ) -> Result<&'a str, CivilError> {
        format_rfc3339_into_with(*self, buf, seconds)
    }

    /// Normalizes this timestamp to UTC and formats it as RFC 3339 (`...Z`) into a caller-supplied
    /// 32-byte stack buffer without allocating, using compact fractional seconds
    /// ([`SecondsFormat::Compact`]).
    #[inline]
    pub fn format_rfc3339_utc_into<'a>(&self, buf: &'a mut [u8; 32]) -> Result<&'a str, CivilError> {
        format_rfc3339_utc_into(*self, buf)
    }

    /// Normalizes this timestamp to UTC and formats it as RFC 3339 (`...Z`) into a caller-supplied
    /// 32-byte stack buffer without allocating, using the requested fractional-second precision.
    ///
    /// Excess fractional digits below `seconds` are truncated without rounding.
    #[inline]
    pub fn format_rfc3339_utc_into_with<'a>(
        &self,
        buf: &'a mut [u8; 32],
        seconds: SecondsFormat,
    ) -> Result<&'a str, CivilError> {
        format_rfc3339_utc_into_with(*self, buf, seconds)
    }
}

impl FromStr for CivilDateTime {
    type Err = CivilError;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_rfc3339(s)
    }
}

#[inline]
const fn validate_offset(offset_secs: i32) -> Result<(), CivilError> {
    if offset_secs < -MAX_OFFSET_SECS || offset_secs > MAX_OFFSET_SECS {
        return Err(CivilError::InvalidOffset);
    }
    Ok(())
}

/// Returns `true` if `year` is a leap year in the proleptic Gregorian calendar.
#[inline]
pub const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Returns the number of days in `month` (`1..=12`) of `year`, or `0` for an invalid month.
#[inline]
pub const fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's `days_from_civil`: converts a proleptic Gregorian `(year, month, day)` into
/// signed days since `1970-01-01`.
#[inline]
pub const fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let y = (year as i64) - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month as i64;
    let d = day as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's `civil_from_days`: converts signed days since `1970-01-01` into a proleptic
/// Gregorian `(year, month, day)`.
///
/// The caller must pass a `days` value whose resulting year fits in `i32` (and does not overflow
/// `days + 719_468`).
#[inline]
pub const fn civil_from_days(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = era * 400 + yoe + if month <= 2 { 1 } else { 0 };
    (year as i32, month as u8, day as u8)
}

const fn checked_civil_from_days(days: i64) -> Option<(i32, u8, u8)> {
    let z = (days as i128) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = era * 400 + yoe + if month <= 2 { 1 } else { 0 };
    if year < (i32::MIN as i128) || year > (i32::MAX as i128) {
        return None;
    }
    Some((year as i32, month as u8, day as u8))
}

/// Parses an RFC 3339 date-time string (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`).
///
/// Accepts uppercase or lowercase `T` and `Z`, treats `-00:00` as zero offset per RFC 3339 §4.3,
/// truncates fractional digits beyond nanoseconds after verifying they are ASCII digits, and
/// rejects leap seconds (`60`), invalid calendar dates (such as `2025-02-29`), and out-of-range
/// offsets (`±24:00`, `±00:60`).
pub fn parse_rfc3339(input: &str) -> Result<CivilDateTime, CivilError> {
    let b = input.as_bytes();
    if b.len() < 20 {
        return Err(CivilError::InvalidFormat);
    }
    if b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return Err(CivilError::InvalidFormat);
    }
    let year = parse_4(b[0], b[1], b[2], b[3])?;
    let month = parse_2(b[5], b[6])?;
    let day = parse_2(b[8], b[9])?;
    let hour = parse_2(b[11], b[12])?;
    let minute = parse_2(b[14], b[15])?;
    let second = parse_2(b[17], b[18])?;

    let mut i = 19;
    let mut nanosecond = 0_u32;
    if b[i] == b'.' {
        i += 1;
        let frac_start = i;
        let mut scale = 100_000_000_u32;
        while i < b.len() && b[i].is_ascii_digit() {
            let digit = u32::from(b[i] - b'0');
            if scale > 0 {
                nanosecond += digit * scale;
                scale /= 10;
            }
            i += 1;
        }
        if i == frac_start {
            return Err(CivilError::InvalidFormat);
        }
    }

    if i >= b.len() {
        return Err(CivilError::InvalidFormat);
    }
    let offset_secs = match b[i] {
        b'Z' | b'z' => {
            i += 1;
            0
        }
        b'+' | b'-' => {
            let sign = if b[i] == b'+' { 1_i32 } else { -1_i32 };
            if b.len() - i < 6 || b[i + 3] != b':' {
                return Err(CivilError::InvalidFormat);
            }
            let off_h = parse_2(b[i + 1], b[i + 2])?;
            let off_m = parse_2(b[i + 4], b[i + 5])?;
            if off_h > 23 || off_m > 59 {
                return Err(CivilError::InvalidOffset);
            }
            i += 6;
            sign * (i32::from(off_h) * 3_600 + i32::from(off_m) * 60)
        }
        _ => return Err(CivilError::InvalidFormat),
    };

    if i != b.len() {
        return Err(CivilError::InvalidFormat);
    }

    let dt = CivilDateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
        nanosecond,
        offset_secs,
    };
    dt.validate()?;
    Ok(dt)
}

/// Formats `dt` as an RFC 3339 `String`, omitting fractional digits when `nanosecond == 0` and
/// trimming trailing fractional zeros otherwise ([`SecondsFormat::Compact`]).
///
/// Zero offset formats as `Z`; non-zero offsets must be whole minutes and format as `±HH:MM`.
pub fn format_rfc3339(dt: CivilDateTime) -> Result<String, CivilError> {
    format_rfc3339_with(dt, SecondsFormat::Compact)
}

/// Formats `dt` as an RFC 3339 `String` using the requested fractional-second precision.
///
/// Zero offset formats as `Z`; non-zero offsets must be whole minutes and format as `±HH:MM`.
/// Excess fractional digits below `seconds` are truncated without rounding (for example,
/// `1969-12-31T23:59:59.999999999Z` formats as `1969-12-31T23:59:59.999Z` with
/// [`SecondsFormat::Millis`]).
pub fn format_rfc3339_with(
    dt: CivilDateTime,
    seconds: SecondsFormat,
) -> Result<String, CivilError> {
    let mut buf = [0_u8; MAX_RFC3339_LEN];
    let s = format_rfc3339_into_with(dt, &mut buf, seconds)?;
    Ok(String::from(s))
}

/// Formats `dt` as RFC 3339 into `buf` without heap allocation using [`SecondsFormat::Compact`],
/// returning the written UTF-8 slice.
pub fn format_rfc3339_into(
    dt: CivilDateTime,
    buf: &mut [u8; MAX_RFC3339_LEN],
) -> Result<&str, CivilError> {
    format_rfc3339_into_with(dt, buf, SecondsFormat::Compact)
}

/// Formats `dt` as RFC 3339 into `buf` without heap allocation using the requested
/// fractional-second precision, returning the written UTF-8 slice.
///
/// Excess fractional digits below `seconds` are truncated without rounding.
pub fn format_rfc3339_into_with(
    dt: CivilDateTime,
    buf: &mut [u8; MAX_RFC3339_LEN],
    seconds: SecondsFormat,
) -> Result<&str, CivilError> {
    let len = write_rfc3339_bytes(dt, buf, seconds)?;
    core::str::from_utf8(&buf[..len]).map_err(|_| CivilError::InvalidFormat)
}

/// Normalizes `dt` to UTC and formats it as RFC 3339 (`...Z`) into a 32-byte stack buffer without
/// heap allocation using [`SecondsFormat::Compact`] (at most [`MAX_RFC3339_UTC_LEN`] = 30 bytes
/// are written).
pub fn format_rfc3339_utc_into(dt: CivilDateTime, buf: &mut [u8; 32]) -> Result<&str, CivilError> {
    format_rfc3339_utc_into_with(dt, buf, SecondsFormat::Compact)
}

/// Normalizes `dt` to UTC and formats it as RFC 3339 (`...Z`) into a 32-byte stack buffer without
/// heap allocation using the requested fractional-second precision (at most
/// [`MAX_RFC3339_UTC_LEN`] = 30 bytes are written).
///
/// Excess fractional digits below `seconds` are truncated without rounding.
pub fn format_rfc3339_utc_into_with(
    dt: CivilDateTime,
    buf: &mut [u8; 32],
    seconds: SecondsFormat,
) -> Result<&str, CivilError> {
    let utc = dt.to_utc()?;
    let mut tmp = [0_u8; MAX_RFC3339_LEN];
    let len = write_rfc3339_bytes(utc, &mut tmp, seconds)?;
    buf[..len].copy_from_slice(&tmp[..len]);
    core::str::from_utf8(&buf[..len]).map_err(|_| CivilError::InvalidFormat)
}

fn write_rfc3339_bytes(
    dt: CivilDateTime,
    buf: &mut [u8; MAX_RFC3339_LEN],
    seconds: SecondsFormat,
) -> Result<usize, CivilError> {
    dt.validate()?;
    if dt.year < 0 || dt.year > 9_999 {
        return Err(CivilError::OutOfRange);
    }
    if dt.offset_secs % 60 != 0 {
        return Err(CivilError::InvalidOffset);
    }

    write_4(buf, 0, dt.year as u16);
    buf[4] = b'-';
    write_2(buf, 5, dt.month);
    buf[7] = b'-';
    write_2(buf, 8, dt.day);
    buf[10] = b'T';
    write_2(buf, 11, dt.hour);
    buf[13] = b':';
    write_2(buf, 14, dt.minute);
    buf[16] = b':';
    write_2(buf, 17, dt.second);

    let mut pos = 19;
    match seconds {
        SecondsFormat::Compact => {
            if dt.nanosecond > 0 {
                buf[pos] = b'.';
                pos += 1;
                let mut rem = dt.nanosecond;
                let mut digits = [0_u8; 9];
                let mut idx = 9;
                while idx > 0 {
                    idx -= 1;
                    digits[idx] = b'0' + ((rem % 10) as u8);
                    rem /= 10;
                }
                let mut frac_len = 9;
                while frac_len > 1 && digits[frac_len - 1] == b'0' {
                    frac_len -= 1;
                }
                buf[pos..pos + frac_len].copy_from_slice(&digits[..frac_len]);
                pos += frac_len;
            }
        }
        SecondsFormat::Secs => {}
        SecondsFormat::Millis => {
            pos = write_fixed_frac(buf, pos, dt.nanosecond, 3);
        }
        SecondsFormat::Micros => {
            pos = write_fixed_frac(buf, pos, dt.nanosecond, 6);
        }
        SecondsFormat::Nanos => {
            pos = write_fixed_frac(buf, pos, dt.nanosecond, 9);
        }
        SecondsFormat::AutoSi => {
            if dt.nanosecond == 0 {
            } else if dt.nanosecond % 1_000_000 == 0 {
                pos = write_fixed_frac(buf, pos, dt.nanosecond, 3);
            } else if dt.nanosecond % 1_000 == 0 {
                pos = write_fixed_frac(buf, pos, dt.nanosecond, 6);
            } else {
                pos = write_fixed_frac(buf, pos, dt.nanosecond, 9);
            }
        }
    }

    if dt.offset_secs == 0 {
        buf[pos] = b'Z';
        pos += 1;
    } else {
        let (sign, abs_secs) = if dt.offset_secs > 0 {
            (b'+', dt.offset_secs as u32)
        } else {
            (b'-', dt.offset_secs.unsigned_abs())
        };
        let total_mins = abs_secs / 60;
        let off_h = (total_mins / 60) as u8;
        let off_m = (total_mins % 60) as u8;
        buf[pos] = sign;
        write_2(buf, pos + 1, off_h);
        buf[pos + 3] = b':';
        write_2(buf, pos + 4, off_m);
        pos += 6;
    }

    Ok(pos)
}

#[inline]
fn parse_digit(byte: u8) -> Result<u8, CivilError> {
    if byte.is_ascii_digit() {
        Ok(byte - b'0')
    } else {
        Err(CivilError::InvalidFormat)
    }
}

#[inline]
fn parse_2(hi: u8, lo: u8) -> Result<u8, CivilError> {
    Ok(parse_digit(hi)? * 10 + parse_digit(lo)?)
}

#[inline]
fn parse_4(b0: u8, b1: u8, b2: u8, b3: u8) -> Result<i32, CivilError> {
    let hi = i32::from(parse_2(b0, b1)?);
    let lo = i32::from(parse_2(b2, b3)?);
    Ok(hi * 100 + lo)
}

#[inline]
fn write_2(buf: &mut [u8], pos: usize, val: u8) {
    buf[pos] = b'0' + (val / 10);
    buf[pos + 1] = b'0' + (val % 10);
}

#[inline]
fn write_3(buf: &mut [u8], pos: usize, val: u32) {
    buf[pos] = b'0' + ((val / 100) as u8);
    buf[pos + 1] = b'0' + (((val / 10) % 10) as u8);
    buf[pos + 2] = b'0' + ((val % 10) as u8);
}

#[inline]
fn write_fixed_frac(
    buf: &mut [u8; MAX_RFC3339_LEN],
    pos: usize,
    nanosecond: u32,
    width: usize,
) -> usize {
    buf[pos] = b'.';
    write_3(buf, pos + 1, nanosecond / 1_000_000);
    if width >= 6 {
        write_3(buf, pos + 4, (nanosecond / 1_000) % 1_000);
    }
    if width >= 9 {
        write_3(buf, pos + 7, nanosecond % 1_000);
    }
    pos + 1 + width
}

#[inline]
fn write_4(buf: &mut [u8], pos: usize, val: u16) {
    buf[pos] = b'0' + ((val / 1_000) as u8);
    buf[pos + 1] = b'0' + (((val / 100) % 10) as u8);
    buf[pos + 2] = b'0' + (((val / 10) % 10) as u8);
    buf[pos + 3] = b'0' + ((val % 10) as u8);
}
