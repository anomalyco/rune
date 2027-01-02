//! Pure, platform-independent validation, mapping, and Android wire-format decoding helpers for
//! [`crate::calendar`].
//!
//! Compiles on every test target without `EventKit`, JNI, or `rune-json`.

use std::ops::Range;

use super::{CalendarError, CalendarEvent, MAX_QUERY_SPAN_MS};

#[cfg(any(
    all(any(target_os = "ios", target_os = "android"), feature = "calendar"),
    test
))]
use super::{CalendarAccess, CalendarKind, EventStatus};

/// Maximum number of event occurrences returned by a single native query.
#[cfg(any(
    all(any(target_os = "ios", target_os = "android"), feature = "calendar"),
    test
))]
pub(crate) const MAX_EVENTS: usize = 10_000;

/// Maximum serialized payload size accepted from `dev.rune.RuneCalendar.queryEvents`.
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const MAX_ANDROID_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

/// `Activity.requestPermissions` request code for `android.permission.READ_CALENDAR` (matches
/// `RuneView.REQUEST_CODE_READ_CALENDAR` and `RuneActivity.REQUEST_CODE_READ_CALENDAR`).
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const REQUEST_CODE_READ_CALENDAR: i32 = 0x5269;

/// Validates a half-open Unix-epoch-millisecond query range.
pub(crate) fn validate_range(range: &Range<i64>) -> Result<(), CalendarError> {
    if range.end < range.start {
        return Err(CalendarError::InvalidRange(format!(
            "end ({}) is before start ({})",
            range.end, range.start
        )));
    }
    let Some(span) = range.end.checked_sub(range.start) else {
        return Err(CalendarError::InvalidRange(
            "range span overflows i64".to_owned(),
        ));
    };
    if span > MAX_QUERY_SPAN_MS {
        return Err(CalendarError::InvalidRange(format!(
            "range span ({span} ms) exceeds maximum of {MAX_QUERY_SPAN_MS} ms (4 years)"
        )));
    }
    Ok(())
}

/// Returns `true` when an event spanning `[start_ms, end_ms)` overlaps the non-empty half-open
/// query `range`. Zero-duration events (`start_ms == end_ms`) match when `range.contains(&start_ms)`.
pub(crate) const fn event_overlaps_range(start_ms: i64, end_ms: i64, range: &Range<i64>) -> bool {
    if range.start >= range.end {
        return false;
    }
    if end_ms <= start_ms {
        return start_ms >= range.start && start_ms < range.end;
    }
    start_ms < range.end && end_ms > range.start
}

/// Deterministically sorts expanded events by `(start_ms, end_ms, id, occurrence_ms)`.
pub(crate) fn sort_events(events: &mut [CalendarEvent]) {
    events.sort_by(|a, b| {
        a.start_ms
            .cmp(&b.start_ms)
            .then_with(|| a.end_ms.cmp(&b.end_ms))
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.occurrence_ms.cmp(&b.occurrence_ms))
    });
}

// ---------------------------------------------------------------------------
// iOS (EventKit) pure helpers
// ---------------------------------------------------------------------------

/// `EKAuthorizationStatusNotDetermined`.
#[cfg(any(all(target_os = "ios", feature = "calendar"), test))]
pub(crate) const EK_AUTH_NOT_DETERMINED: isize = 0;
/// `EKAuthorizationStatusWriteOnly` (iOS 17+).
#[cfg(any(all(target_os = "ios", feature = "calendar"), test))]
pub(crate) const EK_AUTH_WRITE_ONLY: isize = 4;

/// Maps an `EKAuthorizationStatus` (`NSInteger`) raw value to [`CalendarAccess`].
///
/// Raw value `3` is `EKAuthorizationStatusFullAccess` on iOS 17+ and the legacy
/// `EKAuthorizationStatusAuthorized` on iOS 15–16. Raw value `4` (`EKAuthorizationStatusWriteOnly`)
/// maps to [`CalendarAccess::Denied`] because write-only access cannot read events.
#[cfg(any(all(target_os = "ios", feature = "calendar"), test))]
pub(crate) const fn map_ek_authorization_status(raw: isize) -> CalendarAccess {
    match raw {
        0 => CalendarAccess::NotDetermined,
        1 => CalendarAccess::Restricted,
        2 | 4 => CalendarAccess::Denied,
        3 => CalendarAccess::Allowed,
        _ => CalendarAccess::Unsupported,
    }
}

/// Returns `true` when iOS `request_access` should invoke EventKit's prompt for `raw_status`.
///
/// On iOS 17+ (`supports_full_access == true`), an app currently holding write-only access (`4`)
/// may still request an upgrade to full access.
#[cfg(any(all(target_os = "ios", feature = "calendar"), test))]
pub(crate) const fn should_prompt_ek(raw_status: isize, supports_full_access: bool) -> bool {
    raw_status == EK_AUTH_NOT_DETERMINED
        || (supports_full_access && raw_status == EK_AUTH_WRITE_ONLY)
}

/// Returns the `Info.plist` usage-description key required before prompting EventKit.
#[cfg(any(all(target_os = "ios", feature = "calendar"), test))]
pub(crate) const fn ios_usage_description_key(supports_full_access: bool) -> &'static str {
    if supports_full_access {
        "NSCalendarsFullAccessUsageDescription"
    } else {
        "NSCalendarsUsageDescription"
    }
}

/// Returns `true` when an `Info.plist` usage-description string is present and non-blank.
#[cfg(any(all(target_os = "ios", feature = "calendar"), test))]
pub(crate) fn is_valid_usage_description(val: Option<&str>) -> bool {
    val.is_some_and(|s| !s.trim().is_empty())
}

/// Maps an `EKEventStatus` (`NSInteger`) raw value to [`EventStatus`].
#[cfg(any(all(target_os = "ios", feature = "calendar"), test))]
pub(crate) const fn map_ek_event_status(raw: isize) -> EventStatus {
    match raw {
        1 => EventStatus::Confirmed,
        2 => EventStatus::Tentative,
        3 => EventStatus::Cancelled,
        _ => EventStatus::None,
    }
}

/// Maps an `EKCalendarType` (`NSInteger`) raw value to [`CalendarKind`].
#[cfg(any(all(target_os = "ios", feature = "calendar"), test))]
pub(crate) const fn map_ek_calendar_type(raw: isize) -> CalendarKind {
    match raw {
        0..=2 => CalendarKind::Regular, // Local, CalDAV, Exchange
        3 => CalendarKind::Subscribed,  // Subscription
        4 => CalendarKind::Birthday,    // Birthday
        _ => CalendarKind::Other,
    }
}

/// Returns `true` when an iOS all-day event's `end_day_start_ms` (from `startOfDayForDate:endDate`)
/// should be advanced by one calendar day to form an exclusive local-midnight end bound.
///
/// EventKit represents a single-day all-day event as `00:00:00`..=`23:59:59`, so
/// `raw_end_ms > end_day_start_ms` and we advance to the next day's `00:00:00`. If a store already
/// returned an exclusive `00:00:00` strictly after `start_ms`, it is kept as-is.
#[cfg(any(all(target_os = "ios", feature = "calendar"), test))]
pub(crate) const fn should_advance_ios_all_day_end(
    start_ms: i64,
    raw_end_ms: i64,
    end_day_start_ms: i64,
) -> bool {
    raw_end_ms > end_day_start_ms || end_day_start_ms <= start_ms
}

/// Converts an `NSDate.timeIntervalSince1970` (`f64` seconds) to Unix epoch milliseconds,
/// returning `None` for non-finite values or values outside `i64`.
#[cfg(any(all(target_os = "ios", feature = "calendar"), test))]
pub(crate) fn seconds_to_epoch_ms(secs: f64) -> Option<i64> {
    if !secs.is_finite() {
        return None;
    }
    let ms = (secs * 1000.0).round();
    if !ms.is_finite() || ms < (i64::MIN as f64) || ms >= (i64::MAX as f64) {
        return None;
    }
    Some(ms as i64)
}

// ---------------------------------------------------------------------------
// Android (CalendarContract) pure helpers & binary wire decoder
// ---------------------------------------------------------------------------

/// `RuneCalendar.ACCESS_NOT_DETERMINED`.
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const ANDROID_ACCESS_NOT_DETERMINED: i32 = 0;
/// `RuneCalendar.ACCESS_ALLOWED`.
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const ANDROID_ACCESS_ALLOWED: i32 = 1;
/// `RuneCalendar.ACCESS_DENIED`.
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const ANDROID_ACCESS_DENIED: i32 = 2;
/// `RuneCalendar.ACCESS_PROMPTED` (returned by `requestAccess` when a system dialog was started).
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const ANDROID_ACCESS_PROMPTED: i32 = 3;

/// `CalendarContract.CalendarColumns.CAL_ACCESS_CONTRIBUTOR`.
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const ANDROID_CAL_ACCESS_CONTRIBUTOR: i32 = 500;

/// Wire-format version emitted by `dev.rune.RuneCalendar.queryEvents`.
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const ANDROID_WIRE_VERSION: u8 = 1;
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const ANDROID_WIRE_OK: u8 = 0;
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const ANDROID_WIRE_PERMISSION_DENIED: u8 = 1;
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const ANDROID_WIRE_ERROR: u8 = 2;

/// Maps a status code returned by `RuneCalendar.accessStatus` to [`CalendarAccess`].
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const fn map_android_access_status(code: i32) -> CalendarAccess {
    match code {
        ANDROID_ACCESS_NOT_DETERMINED => CalendarAccess::NotDetermined,
        ANDROID_ACCESS_ALLOWED => CalendarAccess::Allowed,
        ANDROID_ACCESS_DENIED => CalendarAccess::Denied,
        _ => CalendarAccess::Unsupported,
    }
}

/// Maps an Android `CalendarContract.EventsColumns.STATUS` value (`None` for SQL `NULL` / `-1`) to
/// [`EventStatus`].
///
/// Note that Android's numeric codes differ from EventKit: `0 = STATUS_TENTATIVE`,
/// `1 = STATUS_CONFIRMED`, `2 = STATUS_CANCELED`.
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const fn map_android_event_status(raw: Option<i32>) -> EventStatus {
    match raw {
        Some(0) => EventStatus::Tentative,
        Some(1) => EventStatus::Confirmed,
        Some(2) => EventStatus::Cancelled,
        _ => EventStatus::None,
    }
}

/// Returns `true` when an Android `CALENDAR_ACCESS_LEVEL` permits editing events
/// (`>= CAL_ACCESS_CONTRIBUTOR`, 500).
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) const fn is_android_calendar_editable(access_level: i32) -> bool {
    access_level >= ANDROID_CAL_ACCESS_CONTRIBUTOR
}

/// Conservatively classifies an Android calendar from its `CalendarContract.Calendars` metadata.
///
/// Because `CalendarContract` has no dedicated type column, editable calendars are always
/// [`CalendarKind::Regular`], known read-only birthday and holiday/ICS-subscription calendars map
/// to [`CalendarKind::Birthday`] and [`CalendarKind::Subscribed`], and other read-only calendars
/// map to [`CalendarKind::Other`].
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) fn classify_android_calendar(
    editable: bool,
    account_type: &str,
    owner_account: &str,
    name: &str,
) -> CalendarKind {
    if editable {
        return CalendarKind::Regular;
    }
    let acct = account_type.to_ascii_lowercase();
    let owner = owner_account.to_ascii_lowercase();
    let cal_name = name.to_ascii_lowercase();

    if owner.ends_with("#contacts@group.v.calendar.google.com")
        || cal_name.ends_with("#contacts@group.v.calendar.google.com")
        || acct.contains("birthday")
    {
        return CalendarKind::Birthday;
    }

    if owner.ends_with("@group.v.calendar.google.com")
        || cal_name.ends_with("@group.v.calendar.google.com")
        || owner.starts_with("http://")
        || owner.starts_with("https://")
        || owner.starts_with("webcal://")
        || cal_name.starts_with("http://")
        || cal_name.starts_with("https://")
        || cal_name.starts_with("webcal://")
        || acct.contains("icsdroid")
        || acct.contains("webcal")
        || acct.contains("subscription")
        || acct.contains("subscribed")
        || acct.contains("holiday")
    {
        return CalendarKind::Subscribed;
    }

    CalendarKind::Other
}

/// Decodes the bounded big-endian binary payload returned by
/// `dev.rune.RuneCalendar.queryEvents(startMs, endMs)`, filters to `range`, and sorts the result.
#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
pub(crate) fn decode_android_events_payload(
    bytes: &[u8],
    range: &Range<i64>,
) -> Result<Vec<CalendarEvent>, CalendarError> {
    if bytes.len() > MAX_ANDROID_PAYLOAD_BYTES {
        return Err(CalendarError::Failed(
            "Android calendar payload exceeded maximum size".to_owned(),
        ));
    }
    let mut r = Reader { bytes, pos: 0 };
    let version = r.read_u8()?;
    if version != ANDROID_WIRE_VERSION {
        return Err(CalendarError::Failed(format!(
            "unsupported Android calendar payload version {version}"
        )));
    }
    let status = r.read_u8()?;
    match status {
        ANDROID_WIRE_PERMISSION_DENIED => {
            return Err(CalendarError::PermissionDenied(CalendarAccess::Denied));
        }
        ANDROID_WIRE_ERROR => {
            let msg = r.read_string()?;
            return Err(CalendarError::Failed(if msg.is_empty() {
                "Android calendar query failed".to_owned()
            } else {
                msg
            }));
        }
        ANDROID_WIRE_OK => {}
        other => {
            return Err(CalendarError::Failed(format!(
                "unknown Android calendar payload status {other}"
            )));
        }
    }

    let count = usize::try_from(r.read_u32()?)
        .map_err(|_| CalendarError::Failed("Android calendar event count overflow".to_owned()))?;
    if count > MAX_EVENTS {
        return Err(CalendarError::Failed(format!(
            "Android calendar event count ({count}) exceeds limit ({MAX_EVENTS})"
        )));
    }
    // Each record is at least 7*4 (string lengths) + 1 + 8 + 8 + 8 + 1 + 4 + 4 = 62 bytes.
    const MIN_RECORD_BYTES: usize = 62;
    if count.saturating_mul(MIN_RECORD_BYTES) > r.remaining() {
        return Err(CalendarError::Failed(
            "truncated Android calendar payload".to_owned(),
        ));
    }

    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let id = r.read_string()?;
        let has_occurrence = r.read_u8()? != 0;
        let raw_occurrence = r.read_i64()?;
        let title = r.read_string()?;
        let start_ms = r.read_i64()?;
        let end_ms = r.read_i64()?.max(start_ms);
        let all_day = r.read_u8()? != 0;
        let raw_status = r.read_i32()?;
        let cal_id = r.read_string()?;
        let cal_title = r.read_string()?;
        let cal_access_level = r.read_i32()?;
        let cal_account_type = r.read_string()?;
        let cal_owner_account = r.read_string()?;
        let cal_name = r.read_string()?;

        if !event_overlaps_range(start_ms, end_ms, range) {
            continue;
        }
        let editable = is_android_calendar_editable(cal_access_level);
        let kind = classify_android_calendar(
            editable,
            &cal_account_type,
            &cal_owner_account,
            &cal_name,
        );
        let status = map_android_event_status((raw_status >= 0).then_some(raw_status));
        out.push(CalendarEvent {
            id,
            occurrence_ms: has_occurrence.then_some(raw_occurrence),
            title,
            start_ms,
            end_ms,
            all_day,
            status,
            calendar: super::CalendarInfo {
                id: cal_id,
                title: cal_title,
                editable,
                kind,
            },
        });
    }
    if r.remaining() != 0 {
        return Err(CalendarError::Failed(
            "trailing bytes in Android calendar payload".to_owned(),
        ));
    }
    sort_events(&mut out);
    Ok(out)
}

#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

#[cfg(any(all(target_os = "android", feature = "calendar"), test))]
impl<'a> Reader<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], CalendarError> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.bytes.len())
            .ok_or_else(|| {
                CalendarError::Failed("truncated Android calendar payload".to_owned())
            })?;
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, CalendarError> {
        Ok(self.take(1)?[0])
    }

    fn read_u32(&mut self) -> Result<u32, CalendarError> {
        let s = self.take(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, CalendarError> {
        let s = self.take(4)?;
        Ok(i32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn read_i64(&mut self) -> Result<i64, CalendarError> {
        let s = self.take(8)?;
        Ok(i64::from_be_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    fn read_string(&mut self) -> Result<String, CalendarError> {
        let len = usize::try_from(self.read_u32()?).map_err(|_| {
            CalendarError::Failed("Android calendar string length overflow".to_owned())
        })?;
        let raw = self.take(len)?;
        std::str::from_utf8(raw)
            .map(str::to_owned)
            .map_err(|_| CalendarError::Failed("invalid UTF-8 in Android calendar payload".to_owned()))
    }
}
