//! Lightweight named IANA time zone conversions (`UTC <-> local wall-clock time`).
//!
//! Kept separate from the `Copy` [`TimeZone`] enum used by [`crate::LocaleFormats`] and
//! [`crate::I18n`]; call [`IanaTimeZone::to_time_zone_at`] to convert a specific instant into a
//! [`TimeZone`] for formatting.
//!
//! Uses zero new third-party dependencies and adds `0 B` of embedded tzdata to WebAssembly:
//! - `"UTC"` and `"Etc/UTC"` take a zero-allocation fast path.
//! - Unix (Linux, macOS, iOS, BSDs, Android) reads the host OS TZif files (and Android `tzdata`
//!   archives) directly, including RFC 8536 POSIX TZ footers.
//! - Windows lazily loads `icu.dll` (`ucal_*`) from `System32` and caches exact constant-offset
//!   transition spans.
//! - `wasm32-unknown-unknown` queries `Intl.DateTimeFormat` (`formatToParts`) and caches
//!   constant-offset day spans (binary-searching DST transition days to the exact second) so
//!   steady-state lookups make zero JS calls.

#[cfg(any(test, unix))]
mod tzif;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(test)]
#[path = "tz_tests.rs"]
mod tests;

use core::error::Error;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::str::FromStr;
use std::borrow::Cow;
#[cfg(unix)]
use std::sync::Arc;

use rune_core::LocalTime;
use rune_time::{CivilDateTime, CivilError, days_from_civil};

use crate::format::TimeZone;

/// Maximum IANA time zone identifier byte length accepted before querying the host backend.
const MAX_IANA_ID_LEN: usize = 255;

/// Half-width (in seconds) of the probe window used when mapping a local wall-clock time to UTC.
/// 25 hours covers every IANA offset (`-16..=+16` h) and full 24-hour date-line jumps.
const MAX_PROBE_OFFSET: i64 = 90_000;

/// Maximum magnitude in seconds supported by OS `f64`-millisecond APIs (`±8.64e15` ms).
#[cfg(any(
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown")
))]
pub(super) const MAX_OS_DATE_SECS: i64 = 8_640_000_000_000;

/// Returns `true` when an ICU4C `UErrorCode` represents a failure (`U_FAILURE(status)`).
/// Non-positive codes are `U_ZERO_ERROR` (`0`) or non-fatal informational warnings (`< 0`).
#[cfg(any(test, target_os = "windows"))]
#[inline]
pub(super) const fn u_failure(status: i32) -> bool {
    status > 0
}

/// Decodes a `ucal_getTimeZoneTransitionDate` outcome without conflating ICU errors (or invalid /
/// out-of-range timestamps) with an absent transition, so callers never cache an unbounded span
/// across a failed query.
#[cfg(any(test, target_os = "windows"))]
#[inline]
pub(super) fn decode_icu_transition(
    found: i8,
    status: i32,
    tr_ms: f64,
) -> Result<Option<i64>, TimeZoneError> {
    const MAX_OS_DATE_MS: f64 = 8.64e15;
    if u_failure(status) {
        return Err(TimeZoneError::Unavailable);
    }
    if found == 0 {
        return Ok(None);
    }
    if !tr_ms.is_finite() || tr_ms.abs() > MAX_OS_DATE_MS {
        return Err(TimeZoneError::OutOfRange);
    }
    Ok(Some((tr_ms as i64).div_euclid(1_000)))
}

/// Half-open UTC epoch-second interval `[start, end)` during which a zone has a constant offset.
/// `None` represents `-∞` for `start` and `+∞` for `end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OffsetSpan {
    pub(super) start: Option<i64>,
    pub(super) end: Option<i64>,
    pub(super) offset_secs: i32,
}

impl OffsetSpan {
    #[inline]
    pub(super) const fn contains(self, utc_secs: i64) -> bool {
        let after_start = match self.start {
            Some(s) => utc_secs >= s,
            None => true,
        };
        let before_end = match self.end {
            Some(e) => utc_secs < e,
            None => true,
        };
        after_start && before_end
    }
}

/// Bounded sorted cache of non-overlapping constant-offset spans, merging adjacent equal-offset
/// spans so steady-state lookups perform zero FFI/JS calls.
#[cfg(any(
    test,
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown")
))]
#[derive(Default)]
pub(super) struct SpanCache {
    spans: Vec<OffsetSpan>,
}

#[cfg(any(
    test,
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown")
))]
const MAX_CACHED_SPANS: usize = 64;

#[cfg(any(
    test,
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown")
))]
impl SpanCache {
    pub(super) fn get(&self, utc_secs: i64) -> Option<OffsetSpan> {
        let idx = self
            .spans
            .partition_point(|s| s.start.is_none_or(|st| st <= utc_secs));
        let prev = self.spans.get(idx.checked_sub(1)?)?;
        prev.contains(utc_secs).then_some(*prev)
    }

    pub(super) fn insert(&mut self, span: OffsetSpan) {
        let s_lo = span.start.map_or(i128::MIN, i128::from);
        let s_hi = span.end.map_or(i128::MAX, i128::from);
        if s_lo >= s_hi {
            return;
        }
        // Drop any existing span overlapping `span`.
        self.spans.retain(|existing| {
            let e_lo = existing.start.map_or(i128::MIN, i128::from);
            let e_hi = existing.end.map_or(i128::MAX, i128::from);
            e_hi <= s_lo || e_lo >= s_hi
        });
        let mut idx = self
            .spans
            .partition_point(|e| e.start.map_or(i128::MIN, i128::from) < s_lo);
        self.spans.insert(idx, span);
        // Merge with successor if contiguous and equal offset.
        if idx + 1 < self.spans.len()
            && self.spans[idx].end == self.spans[idx + 1].start
            && self.spans[idx].offset_secs == self.spans[idx + 1].offset_secs
        {
            self.spans[idx].end = self.spans[idx + 1].end;
            self.spans.remove(idx + 1);
        }
        // Merge with predecessor if contiguous and equal offset.
        if idx > 0
            && self.spans[idx - 1].end == self.spans[idx].start
            && self.spans[idx - 1].offset_secs == self.spans[idx].offset_secs
        {
            self.spans[idx - 1].end = self.spans[idx].end;
            self.spans.remove(idx);
            idx -= 1;
        }
        if self.spans.len() > MAX_CACHED_SPANS {
            if idx * 2 >= self.spans.len() {
                self.spans.remove(0);
            } else {
                self.spans.pop();
            }
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.spans.len()
    }
}

/// Strategy for resolving ambiguous (fall-back fold) or non-existent (spring-forward gap) local
/// wall-clock times.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Disambiguation {
    /// Default (matches Temporal and `jiff`): choose the earlier instant on a fall-back fold and
    /// shift forward across a spring-forward gap.
    #[default]
    Compatible,
    /// Choose the earlier instant on a fold and shift backward across a gap.
    Earlier,
    /// Choose the later instant on a fold and shift forward across a gap.
    Later,
    /// Return [`TimeZoneError::Ambiguous`] on a fold and [`TimeZoneError::NonExistent`] on a gap.
    Reject,
}

/// Result of mapping a local wall-clock [`CivilDateTime`] into an [`IanaTimeZone`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LocalMapping {
    /// The wall-clock time corresponds to a single unique instant.
    Single(CivilDateTime),
    /// The wall-clock time occurs twice during a fall-back DST fold.
    Ambiguous {
        /// First (pre-transition) occurrence.
        earlier: CivilDateTime,
        /// Second (post-transition) occurrence.
        later: CivilDateTime,
    },
    /// The wall-clock time was skipped during a spring-forward DST gap.
    Gap {
        /// Instant obtained by shifting backward by the gap duration (`local - after_offset`).
        earlier: CivilDateTime,
        /// Instant obtained by shifting forward by the gap duration (`local - before_offset`).
        later: CivilDateTime,
        /// UTC offset east of UTC immediately before the transition, in seconds.
        before_offset_secs: i32,
        /// UTC offset east of UTC immediately after the transition, in seconds.
        after_offset_secs: i32,
    },
}

impl LocalMapping {
    /// Resolves this mapping into a single zoned [`CivilDateTime`] according to `disambiguation`.
    pub const fn resolve(
        self,
        disambiguation: Disambiguation,
    ) -> Result<CivilDateTime, TimeZoneError> {
        match self {
            Self::Single(dt) => Ok(dt),
            Self::Ambiguous { earlier, later } => match disambiguation {
                Disambiguation::Compatible | Disambiguation::Earlier => Ok(earlier),
                Disambiguation::Later => Ok(later),
                Disambiguation::Reject => Err(TimeZoneError::Ambiguous),
            },
            Self::Gap { earlier, later, .. } => match disambiguation {
                Disambiguation::Compatible | Disambiguation::Later => Ok(later),
                Disambiguation::Earlier => Ok(earlier),
                Disambiguation::Reject => Err(TimeZoneError::NonExistent),
            },
        }
    }
}

/// Error returned when parsing an [`IanaTimeZone`] or converting between UTC and local wall time.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimeZoneError {
    /// The input is not a valid or known IANA time zone identifier.
    InvalidName,
    /// The host platform could not load system time zone data for this identifier.
    Unavailable,
    /// The supplied [`CivilDateTime`] contains invalid date, time, or offset fields.
    InvalidDateTime(CivilError),
    /// The local wall-clock time is ambiguous (fall-back fold) under [`Disambiguation::Reject`].
    Ambiguous,
    /// The local wall-clock time does not exist (spring-forward gap) under [`Disambiguation::Reject`].
    NonExistent,
    /// The instant falls outside the representable or OS-supported range.
    OutOfRange,
}

impl fmt::Display for TimeZoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName => f.write_str("invalid or unknown IANA time zone identifier"),
            Self::Unavailable => f.write_str("system time zone data is unavailable"),
            Self::InvalidDateTime(err) => err.fmt(f),
            Self::Ambiguous => f.write_str("local wall-clock time is ambiguous (DST fold)"),
            Self::NonExistent => f.write_str("local wall-clock time does not exist (DST gap)"),
            Self::OutOfRange => f.write_str("timestamp is outside the supported time zone range"),
        }
    }
}

impl Error for TimeZoneError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidDateTime(err) => Some(err),
            _ => None,
        }
    }
}

#[derive(Clone)]
enum Backend {
    Utc,
    #[cfg(unix)]
    Tzif(Arc<tzif::TzifData>),
    #[cfg(target_os = "windows")]
    Windows(windows::WindowsTz),
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    Web(web::WebTz),
}

/// A parsed, named IANA time zone (for example `"UTC"`, `"Europe/Lisbon"`, or `"America/New_York"`).
///
/// Equality and hashing compare the zone identifier string returned by [`Self::as_str`].
#[derive(Clone)]
pub struct IanaTimeZone {
    id: Cow<'static, str>,
    backend: Backend,
}

impl fmt::Debug for IanaTimeZone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("IanaTimeZone")
            .field(&self.id.as_ref())
            .finish()
    }
}

impl fmt::Display for IanaTimeZone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.id)
    }
}

impl Default for IanaTimeZone {
    #[inline]
    fn default() -> Self {
        Self::UTC
    }
}

impl PartialEq for IanaTimeZone {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for IanaTimeZone {}

impl Hash for IanaTimeZone {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl FromStr for IanaTimeZone {
    type Err = TimeZoneError;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl IanaTimeZone {
    /// Coordinated Universal Time (`UTC+00:00`) with zero heap allocation.
    pub const UTC: Self = Self {
        id: Cow::Borrowed("UTC"),
        backend: Backend::Utc,
    };

    /// Parses and validates an IANA time zone identifier against the host OS / browser tzdb.
    ///
    /// `"UTC"` and `"Etc/UTC"` take a zero-allocation fast path without consulting the host.
    pub fn parse(id: &str) -> Result<Self, TimeZoneError> {
        if id == "UTC" {
            return Ok(Self::UTC);
        }
        if id == "Etc/UTC" {
            return Ok(Self {
                id: Cow::Borrowed("Etc/UTC"),
                backend: Backend::Utc,
            });
        }
        if !is_valid_iana_id(id) {
            return Err(TimeZoneError::InvalidName);
        }
        #[cfg(unix)]
        {
            tzif::load(id).map(|data| Self {
                id: Cow::Owned(id.to_owned()),
                backend: Backend::Tzif(Arc::new(data)),
            })
        }
        #[cfg(target_os = "windows")]
        {
            windows::open(id).map(|tz| Self {
                id: Cow::Owned(id.to_owned()),
                backend: Backend::Windows(tz),
            })
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            web::open(id).map(|tz| Self {
                id: Cow::Owned(id.to_owned()),
                backend: Backend::Web(tz),
            })
        }
        #[cfg(not(any(
            unix,
            target_os = "windows",
            all(target_arch = "wasm32", target_os = "unknown")
        )))]
        {
            let _ = id;
            Err(TimeZoneError::Unavailable)
        }
    }

    #[cfg(all(test, unix))]
    pub(super) fn from_tzif_for_test(id: &'static str, data: tzif::TzifData) -> Self {
        Self {
            id: Cow::Borrowed(id),
            backend: Backend::Tzif(Arc::new(data)),
        }
    }

    /// Returns the IANA time zone identifier string (e.g. `"America/New_York"`).
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.id
    }

    fn span_at(&self, utc_secs: i64) -> Result<OffsetSpan, TimeZoneError> {
        match &self.backend {
            Backend::Utc => Ok(OffsetSpan {
                start: None,
                end: None,
                offset_secs: 0,
            }),
            #[cfg(unix)]
            Backend::Tzif(data) => data.span_at(utc_secs),
            #[cfg(target_os = "windows")]
            Backend::Windows(tz) => tz.span_at(utc_secs),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Backend::Web(tz) => tz.span_at(utc_secs),
        }
    }

    /// Returns the UTC offset (in seconds east of UTC) at signed Unix epoch seconds `utc_secs`.
    #[inline]
    pub fn offset_secs_at(&self, utc_secs: i64) -> Result<i32, TimeZoneError> {
        Ok(self.span_at(utc_secs)?.offset_secs)
    }

    /// Returns the UTC offset (in seconds east of UTC) at signed Unix epoch milliseconds `epoch_ms`.
    #[inline]
    pub fn offset_secs_at_ms(&self, epoch_ms: i64) -> Result<i32, TimeZoneError> {
        self.offset_secs_at(epoch_ms.div_euclid(1_000))
    }

    /// Returns a [`TimeZone`] fixed to this zone's offset at `epoch_ms`, suitable for
    /// [`crate::LocaleFormats`] and [`crate::I18n`] formatting calls.
    #[inline]
    pub fn to_time_zone_at(&self, epoch_ms: i64) -> Result<TimeZone, TimeZoneError> {
        if matches!(self.backend, Backend::Utc) {
            return Ok(TimeZone::Utc);
        }
        Ok(TimeZone::FixedOffset(self.offset_secs_at_ms(epoch_ms)?))
    }

    /// Converts signed Unix epoch `(utc_secs, nanosecond)` into local wall time with `offset_secs`
    /// set to this zone's offset east of UTC.
    pub fn to_local(&self, utc_secs: i64, nanosecond: u32) -> Result<CivilDateTime, TimeZoneError> {
        let offset_secs = self.offset_secs_at(utc_secs)?;
        make_zoned(utc_secs, nanosecond, offset_secs)
    }

    /// Converts signed Unix epoch milliseconds into local wall time with `offset_secs` set.
    #[inline]
    pub fn to_local_ms(&self, epoch_ms: i64) -> Result<CivilDateTime, TimeZoneError> {
        let secs = epoch_ms.div_euclid(1_000);
        let nanos = (epoch_ms.rem_euclid(1_000) as u32) * 1_000_000;
        self.to_local(secs, nanos)
    }

    /// Converts signed Unix epoch milliseconds into a [`LocalTime`] at this zone's offset.
    #[inline]
    pub fn to_local_time(&self, epoch_ms: i64) -> Result<LocalTime, TimeZoneError> {
        Ok(LocalTime::at_offset(
            epoch_ms,
            self.offset_secs_at_ms(epoch_ms)?,
        ))
    }

    /// Maps `local`'s calendar date, time of day, and `nanosecond` as a wall-clock time in `self`
    /// (ignoring `local.offset_secs`), exposing DST folds and gaps explicitly.
    pub fn map_local(&self, local: CivilDateTime) -> Result<LocalMapping, TimeZoneError> {
        local.validate().map_err(TimeZoneError::InvalidDateTime)?;
        let days = i128::from(days_from_civil(local.year, local.month, local.day));
        let sod = i128::from(local.hour) * 3_600
            + i128::from(local.minute) * 60
            + i128::from(local.second);
        let local_secs =
            i64::try_from(days * 86_400 + sod).map_err(|_| TimeZoneError::OutOfRange)?;
        if matches!(self.backend, Backend::Utc) {
            let dt = CivilDateTime::from_unix_timestamp(local_secs, local.nanosecond)
                .map_err(|_| TimeZoneError::OutOfRange)?;
            return Ok(LocalMapping::Single(dt));
        }
        let mid = self.span_at(local_secs)?;
        let lo = local_secs.saturating_sub(MAX_PROBE_OFFSET);
        let hi = local_secs.saturating_add(MAX_PROBE_OFFSET);
        if mid.contains(lo) && mid.contains(hi) {
            let utc_secs = local_secs
                .checked_sub(i64::from(mid.offset_secs))
                .ok_or(TimeZoneError::OutOfRange)?;
            return Ok(LocalMapping::Single(make_zoned(
                utc_secs,
                local.nanosecond,
                mid.offset_secs,
            )?));
        }
        map_local_with_probe(local_secs, local.nanosecond, lo, hi, |t| self.span_at(t))
    }

    /// Resolves `local`'s wall-clock fields (ignoring `local.offset_secs`) into a zoned
    /// [`CivilDateTime`] in `self` using `disambiguation`.
    #[inline]
    pub fn resolve_local(
        &self,
        local: CivilDateTime,
        disambiguation: Disambiguation,
    ) -> Result<CivilDateTime, TimeZoneError> {
        self.map_local(local)?.resolve(disambiguation)
    }

    /// Converts `local`'s wall-clock fields (ignoring `local.offset_secs`) into UTC
    /// (`offset_secs == 0`) using [`Disambiguation::Compatible`] (earliest on fold, shifted
    /// forward on gap).
    #[inline]
    pub fn to_utc(&self, local: CivilDateTime) -> Result<CivilDateTime, TimeZoneError> {
        self.to_utc_with(local, Disambiguation::Compatible)
    }

    /// Converts `local`'s wall-clock fields (ignoring `local.offset_secs`) into UTC
    /// (`offset_secs == 0`) using `disambiguation`.
    #[inline]
    pub fn to_utc_with(
        &self,
        local: CivilDateTime,
        disambiguation: Disambiguation,
    ) -> Result<CivilDateTime, TimeZoneError> {
        self.resolve_local(local, disambiguation)?
            .to_utc()
            .map_err(|_| TimeZoneError::OutOfRange)
    }

    /// Converts `local`'s wall-clock fields (ignoring `local.offset_secs`) into signed Unix epoch
    /// milliseconds (truncating sub-millisecond nanoseconds toward `-∞`).
    pub fn to_epoch_ms(
        &self,
        local: CivilDateTime,
        disambiguation: Disambiguation,
    ) -> Result<i64, TimeZoneError> {
        let resolved = self.resolve_local(local, disambiguation)?;
        let secs = resolved
            .to_unix_secs()
            .map_err(|_| TimeZoneError::OutOfRange)?;
        let ms = i128::from(secs) * 1_000 + i128::from(resolved.nanosecond / 1_000_000);
        i64::try_from(ms).map_err(|_| TimeZoneError::OutOfRange)
    }
}

pub(super) fn make_zoned(
    utc_secs: i64,
    nanosecond: u32,
    offset_secs: i32,
) -> Result<CivilDateTime, TimeZoneError> {
    let utc = CivilDateTime::from_unix_timestamp(utc_secs, nanosecond)
        .map_err(|_| TimeZoneError::OutOfRange)?;
    utc.to_offset(offset_secs)
        .map_err(|_| TimeZoneError::OutOfRange)
}

pub(super) fn map_local_with_probe(
    local_secs: i64,
    nanosecond: u32,
    lo: i64,
    hi: i64,
    span_at: impl Fn(i64) -> Result<OffsetSpan, TimeZoneError>,
) -> Result<LocalMapping, TimeZoneError> {
    let mut spans = Vec::with_capacity(4);
    let mut probe = lo;
    for _ in 0..32 {
        let sp = match span_at(probe) {
            Ok(s) => s,
            Err(TimeZoneError::OutOfRange) if probe < local_secs => {
                probe = local_secs;
                continue;
            }
            Err(TimeZoneError::OutOfRange) if probe > local_secs => break,
            Err(err) => return Err(err),
        };
        spans.push(sp);
        let Some(next) = sp.end else { break };
        if next > hi || next <= probe {
            break;
        }
        probe = next;
    }
    let mut matches: Vec<(i64, i32)> = Vec::with_capacity(2);
    for &sp in &spans {
        if let Some(cand) = local_secs.checked_sub(i64::from(sp.offset_secs))
            && sp.contains(cand)
            && matches.last().is_none_or(|&(prev, _)| prev != cand)
        {
            matches.push((cand, sp.offset_secs));
        }
    }
    if matches.len() == 1 {
        let (u, o) = matches[0];
        return Ok(LocalMapping::Single(make_zoned(u, nanosecond, o)?));
    }
    if let (Some(&(u0, o0)), Some(&(u1, o1))) = (matches.first(), matches.last()) {
        return Ok(LocalMapping::Ambiguous {
            earlier: make_zoned(u0, nanosecond, o0)?,
            later: make_zoned(u1, nanosecond, o1)?,
        });
    }
    let local_i128 = i128::from(local_secs);
    for pair in spans.windows(2) {
        let (prev, next) = (pair[0], pair[1]);
        let Some(t) = prev.end else { continue };
        if next.start != Some(t) || prev.offset_secs >= next.offset_secs {
            continue;
        }
        let before_wall = i128::from(t) + i128::from(prev.offset_secs);
        let after_wall = i128::from(t) + i128::from(next.offset_secs);
        if local_i128 >= before_wall && local_i128 < after_wall {
            let earlier_utc = local_secs
                .checked_sub(i64::from(next.offset_secs))
                .ok_or(TimeZoneError::OutOfRange)?;
            let later_utc = local_secs
                .checked_sub(i64::from(prev.offset_secs))
                .ok_or(TimeZoneError::OutOfRange)?;
            let earlier_off = span_at(earlier_utc)?.offset_secs;
            let later_off = span_at(later_utc)?.offset_secs;
            return Ok(LocalMapping::Gap {
                earlier: make_zoned(earlier_utc, nanosecond, earlier_off)?,
                later: make_zoned(later_utc, nanosecond, later_off)?,
                before_offset_secs: prev.offset_secs,
                after_offset_secs: next.offset_secs,
            });
        }
    }
    Err(TimeZoneError::OutOfRange)
}

/// Validates IANA identifier syntax (no path traversal, empty segments, whitespace, or `:`).
pub(super) fn is_valid_iana_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_IANA_ID_LEN {
        return false;
    }
    for seg in id.split('/') {
        let bytes = seg.as_bytes();
        let Some(&first) = bytes.first() else {
            return false;
        };
        if !first.is_ascii_alphanumeric() || seg == "." || seg == ".." {
            return false;
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-' | b'.'))
        {
            return false;
        }
    }
    true
}
