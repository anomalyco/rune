//! Opt-in, read-only access to the system calendar on iOS and Android.
//!
//! Enable `rune`'s `calendar` Cargo feature (off by default) to activate the native backends:
//!
//! - **iOS (`EventKit`):** links `EventKit.framework` and reads expanded occurrences from
//!   `EKEventStore` (`predicateForEventsWithStartDate:endDate:calendars:` and
//!   `eventsMatchingPredicate:`). Declare a non-empty `NSCalendarsFullAccessUsageDescription` in
//!   your app's `Info.plist` for iOS 17+ (and `NSCalendarsUsageDescription` when targeting
//!   iOS 15–16). In `.app` bundles, [`request_access`] checks for the required key before calling
//!   EventKit and reports [`CalendarAccess::Denied`] when absent instead of triggering a TCC abort.
//! - **Android (`CalendarContract`):** queries `CalendarContract.Instances` (with repeating events
//!   expanded) via `ContentResolver` through `dev.rune.RuneCalendar`. Declare
//!   `<uses-permission android:name="android.permission.READ_CALENDAR" />` in your app's
//!   `AndroidManifest.xml`.
//! - **Other platforms or without `calendar`:** [`available`] returns `false`, [`access`] returns
//!   [`CalendarAccess::Unsupported`], and [`events`] reports [`CalendarError::Unsupported`].
//!
//! Default builds never link `EventKit.framework` and never add `READ_CALENDAR` or calendar usage
//! descriptions to any manifest or `Info.plist`.
//!
//! # Timestamps and all-day events
//!
//! All timestamps are Unix epoch milliseconds (`i64`), matching [`crate::time::LocalTime::at`].
//! All-day events are normalized to half-open `[start_ms, end_ms)` local-time-zone midnights on
//! both platforms (converting Android's UTC-midnight `Instances` bounds and iOS's inclusive
//! `23:59:59` `endDate`).
//!
//! # Headless / memory mode
//!
//! Headless runs (`--snap`, `--script`, `--tree`, `--html`, `App::headless_runtime`, tests,
//! `test-hooks`, and `RUNE_CALENDAR=memory`) never query the host OS or prompt for permissions.
//! Use [`set_headless_access`], [`set_headless_request_result`], [`set_headless_events`], and
//! [`clear_headless_state`] to drive calendar flows deterministically.

use std::fmt;
use std::ops::Range;
use std::sync::{Mutex, OnceLock};

pub(crate) mod plan;

#[cfg(test)]
mod tests;

/// Environment variable that, when set to `memory`, switches this module to the process-wide
/// in-memory backend instead of touching the host OS.
pub const MEMORY_ENV: &str = "RUNE_CALENDAR";

/// Maximum query window accepted by [`events`]: 4 years (1,461 days, matching EventKit's 4-year
/// predicate limit).
pub const MAX_QUERY_SPAN_MS: i64 = 1_461 * 86_400 * 1_000;

/// Authorization status for reading events from the system calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CalendarAccess {
    /// The user has not been asked yet.
    NotDetermined,
    /// Full read access to calendar events is granted.
    Allowed,
    /// Access was refused (including iOS 17+ write-only access, which cannot read events, or a
    /// missing `Info.plist` usage description / `AndroidManifest.xml` `READ_CALENDAR` entry).
    Denied,
    /// Access is restricted by system policy (for example parental controls or MDM).
    Restricted,
    /// This platform or build (without the `calendar` feature) does not support reading the
    /// system calendar.
    Unsupported,
}

impl CalendarAccess {
    /// Returns `true` when reading calendar events is currently allowed.
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allowed)
    }

    /// Returns `true` when this platform and build support reading the system calendar.
    pub const fn is_supported(self) -> bool {
        !matches!(self, Self::Unsupported)
    }
}

/// Confirmation status of a [`CalendarEvent`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EventStatus {
    /// No explicit status was set by the calendar store.
    #[default]
    None,
    /// The event is confirmed.
    Confirmed,
    /// The event is tentative.
    Tentative,
    /// The event is cancelled.
    Cancelled,
}

impl EventStatus {
    /// Returns `true` when the event is [`EventStatus::Cancelled`].
    pub const fn is_cancelled(self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

/// Classification of the calendar that owns a [`CalendarEvent`].
///
/// On iOS this maps directly from `EKCalendarType`. On Android, `CalendarContract.Calendars` has
/// no dedicated calendar-type column, so [`CalendarKind::Birthday`] and
/// [`CalendarKind::Subscribed`] are detected conservatively from known read-only provider metadata
/// (such as Google's `@group.v.calendar.google.com` holiday/contacts calendars and `webcal`/ICS
/// subscription accounts); editable calendars map to [`CalendarKind::Regular`], and other
/// read-only calendars map to [`CalendarKind::Other`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CalendarKind {
    /// A regular local, CalDAV, or Exchange calendar.
    #[default]
    Regular,
    /// A subscribed calendar (such as public holidays or an external `.ics` feed).
    Subscribed,
    /// A contacts / birthday calendar.
    Birthday,
    /// Any other or unclassified calendar (for example an unrecognized read-only Android calendar).
    Other,
}

/// Metadata describing the calendar that owns a [`CalendarEvent`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct CalendarInfo {
    /// Stable platform identifier for the calendar (empty when unavailable).
    pub id: String,
    /// Display title of the calendar (empty when untitled).
    pub title: String,
    /// Whether events in this calendar can be edited (`EKCalendar.allowsContentModifications` on
    /// iOS; `CALENDAR_ACCESS_LEVEL >= CAL_ACCESS_CONTRIBUTOR` on Android).
    pub editable: bool,
    /// Classification of the calendar.
    pub kind: CalendarKind,
}

impl CalendarInfo {
    /// Creates a [`CalendarInfo`] value (useful in headless tests and fixtures).
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        editable: bool,
        kind: CalendarKind,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            editable,
            kind,
        }
    }

    /// Returns `true` when this calendar is classified as [`CalendarKind::Subscribed`].
    pub const fn is_subscribed(&self) -> bool {
        matches!(self.kind, CalendarKind::Subscribed)
    }

    /// Returns `true` when this calendar is classified as [`CalendarKind::Birthday`].
    pub const fn is_birthday(&self) -> bool {
        matches!(self.kind, CalendarKind::Birthday)
    }
}

/// A single event (or expanded occurrence of a repeating event) from the system calendar.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct CalendarEvent {
    /// Stable identifier for the event. Occurrences of the same repeating event (including a
    /// single moved exception) share this identifier.
    pub id: String,
    /// Original start instant (Unix epoch ms) of this occurrence when the event belongs to a
    /// repeating series, or `None` for a standalone event.
    ///
    /// For a moved occurrence, this stays at the originally scheduled occurrence start
    /// (`EKEvent.occurrenceDate` on iOS, `ORIGINAL_INSTANCE_TIME` on Android) while
    /// [`Self::start_ms`] holds the rescheduled start.
    pub occurrence_ms: Option<i64>,
    /// Event title (empty string when untitled).
    pub title: String,
    /// Inclusive start instant in Unix epoch milliseconds.
    ///
    /// For all-day events, normalized to `00:00:00` of the first day in the device's local time
    /// zone.
    pub start_ms: i64,
    /// Exclusive end instant in Unix epoch milliseconds.
    ///
    /// For all-day events, normalized to `00:00:00` of the day after the last day in the device's
    /// local time zone.
    pub end_ms: i64,
    /// Whether the event lasts all day (one or more whole calendar days).
    pub all_day: bool,
    /// Confirmation status of the event.
    pub status: EventStatus,
    /// The calendar that owns this event.
    pub calendar: CalendarInfo,
}

impl CalendarEvent {
    /// Creates a timed, [`EventStatus::None`] [`CalendarEvent`] (useful in headless tests).
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        start_ms: i64,
        end_ms: i64,
        calendar: CalendarInfo,
    ) -> Self {
        Self {
            id: id.into(),
            occurrence_ms: None,
            title: title.into(),
            start_ms,
            end_ms,
            all_day: false,
            status: EventStatus::None,
            calendar,
        }
    }

    /// Sets the original occurrence start timestamp (Unix epoch ms) for a repeating event.
    pub const fn occurrence_ms(mut self, occurrence_ms: Option<i64>) -> Self {
        self.occurrence_ms = occurrence_ms;
        self
    }

    /// Marks whether this event lasts all day.
    pub const fn all_day(mut self, all_day: bool) -> Self {
        self.all_day = all_day;
        self
    }

    /// Sets the confirmation status of this event.
    pub const fn status(mut self, status: EventStatus) -> Self {
        self.status = status;
        self
    }
}

/// Why reading events from the system calendar failed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CalendarError {
    /// This platform or build (without the `calendar` feature) does not support reading the
    /// system calendar.
    Unsupported,
    /// Calendar read access is not currently [`CalendarAccess::Allowed`].
    PermissionDenied(CalendarAccess),
    /// The requested `start..end` range is inverted or exceeds [`MAX_QUERY_SPAN_MS`].
    InvalidRange(String),
    /// The OS calendar query failed or could not be scheduled.
    Failed(String),
}

impl fmt::Display for CalendarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => write!(f, "system calendar access is unsupported in this build"),
            Self::PermissionDenied(status) => {
                write!(f, "system calendar access is not allowed ({status:?})")
            }
            Self::InvalidRange(why) => write!(f, "invalid calendar query range: {why}"),
            Self::Failed(why) => write!(f, "failed to read system calendar events: {why}"),
        }
    }
}

impl std::error::Error for CalendarError {}

#[derive(Default)]
struct HeadlessState {
    access: Option<CalendarAccess>,
    request_result: Option<CalendarAccess>,
    events: Vec<CalendarEvent>,
}

fn headless_state() -> std::sync::MutexGuard<'static, HeadlessState> {
    static STATE: OnceLock<Mutex<HeadlessState>> = OnceLock::new();
    STATE
        .get_or_init(|| Mutex::new(HeadlessState::default()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn headless() -> bool {
    cfg!(any(test, feature = "test-hooks"))
        || crate::credentials::headless_runtime_noted()
        || rune_core::env::var(MEMORY_ENV).is_some_and(|v| v == "memory")
        || crate::app::headless_run().is_some()
        || crate::app::is_headless()
}

/// Sets the in-memory [`CalendarAccess`] returned by [`access`] (and default [`request_access`])
/// in headless mode.
pub fn set_headless_access(access: CalendarAccess) {
    headless_state().access = Some(access);
}

/// Sets the [`CalendarAccess`] returned by [`request_access`] in headless mode and persisted as
/// the current headless access status.
pub fn set_headless_request_result(access: CalendarAccess) {
    headless_state().request_result = Some(access);
}

/// Replaces the in-memory list of events queried by [`events`] in headless mode.
pub fn set_headless_events(events: Vec<CalendarEvent>) {
    headless_state().events = events;
}

/// Clears all headless calendar access overrides, request results, and stored events.
pub fn clear_headless_state() {
    let mut state = headless_state();
    state.access = None;
    state.request_result = None;
    state.events.clear();
}

/// Returns whether the native system calendar backend is compiled into this build (iOS or Android
/// with the `calendar` Cargo feature enabled).
pub const fn available() -> bool {
    cfg!(all(
        any(target_os = "ios", target_os = "android"),
        feature = "calendar"
    ))
}

/// Queries the current calendar read-access status without prompting the user.
pub fn access() -> CalendarAccess {
    if headless() {
        return headless_state()
            .access
            .unwrap_or(CalendarAccess::Unsupported);
    }
    access_live()
}

/// Requests read access to the system calendar and invokes `callback` with the resulting
/// [`CalendarAccess`].
///
/// `callback` may run synchronously on the calling thread (for example in headless mode, when
/// access is already determined, or on unsupported platforms) or asynchronously on an OS callback
/// thread/queue. Forward the result into app state and wake your UI with [`crate::Waker`].
pub fn request_access(callback: impl FnOnce(CalendarAccess) + Send + 'static) {
    if headless() {
        let next = {
            let mut state = headless_state();
            if let Some(answer) = state.request_result {
                state.access = Some(answer);
                answer
            } else {
                state.access.unwrap_or(CalendarAccess::Unsupported)
            }
        };
        callback(next);
        return;
    }
    request_access_live(Box::new(callback));
}

/// Reads calendar events overlapping the half-open Unix-epoch-millisecond `range` (`start..end`),
/// with repeating events expanded and results sorted by `(start_ms, end_ms, id, occurrence_ms)`.
///
/// On iOS and Android (with `calendar` enabled), the OS query runs off the calling thread via
/// [`rune_core::task::spawn_background`] so the UI thread never blocks on EventKit or
/// `ContentResolver`. `callback` may run synchronously on validation failure, unsupported
/// platforms, or in headless mode, or on a background worker thread for live queries.
///
/// An empty range (`range.start == range.end`) returns `Ok(Vec::new())` once access is verified.
/// Inverted ranges (`range.end < range.start`) and spans wider than [`MAX_QUERY_SPAN_MS`] return
/// [`CalendarError::InvalidRange`].
pub fn events(
    range: Range<i64>,
    callback: impl FnOnce(Result<Vec<CalendarEvent>, CalendarError>) + Send + 'static,
) {
    if let Err(err) = plan::validate_range(&range) {
        callback(Err(err));
        return;
    }
    if headless() {
        let result = {
            let state = headless_state();
            let status = state.access.unwrap_or(CalendarAccess::Unsupported);
            match status {
                CalendarAccess::Allowed => {
                    if range.start == range.end {
                        Ok(Vec::new())
                    } else {
                        let mut matched: Vec<CalendarEvent> = state
                            .events
                            .iter()
                            .filter(|ev| {
                                plan::event_overlaps_range(ev.start_ms, ev.end_ms, &range)
                            })
                            .cloned()
                            .collect();
                        plan::sort_events(&mut matched);
                        Ok(matched)
                    }
                }
                CalendarAccess::Unsupported => Err(CalendarError::Unsupported),
                other => Err(CalendarError::PermissionDenied(other)),
            }
        };
        callback(result);
        return;
    }
    events_live(range, Box::new(callback));
}

fn access_live() -> CalendarAccess {
    #[cfg(all(target_os = "ios", feature = "calendar"))]
    {
        return crate::platform::ios::calendar::access();
    }
    #[cfg(all(target_os = "android", feature = "calendar"))]
    {
        return crate::platform::android::calendar_jni::access();
    }
    #[allow(unreachable_code)]
    CalendarAccess::Unsupported
}

fn request_access_live(callback: Box<dyn FnOnce(CalendarAccess) + Send>) {
    #[cfg(all(target_os = "ios", feature = "calendar"))]
    {
        crate::platform::ios::calendar::request_access(callback);
        return;
    }
    #[cfg(all(target_os = "android", feature = "calendar"))]
    {
        crate::platform::android::calendar_jni::request_access(callback);
        return;
    }
    #[allow(unreachable_code)]
    callback(CalendarAccess::Unsupported);
}

fn events_live(
    range: Range<i64>,
    callback: Box<dyn FnOnce(Result<Vec<CalendarEvent>, CalendarError>) + Send>,
) {
    #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "calendar"))]
    {
        let status = access_live();
        match status {
            CalendarAccess::Allowed => {}
            CalendarAccess::Unsupported => {
                callback(Err(CalendarError::Unsupported));
                return;
            }
            other => {
                callback(Err(CalendarError::PermissionDenied(other)));
                return;
            }
        }
        if range.start == range.end {
            callback(Ok(Vec::new()));
            return;
        }
        let slot = std::sync::Arc::new(Mutex::new(Some(callback)));
        let worker_slot = std::sync::Arc::clone(&slot);
        let spawn_res = rune_core::task::spawn_background("rune-calendar", move || {
            let result = query_events_blocking(range);
            let cb = worker_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(cb) = cb {
                cb(result);
            }
        });
        if let Err(err) = spawn_res {
            let cb = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(cb) = cb {
                cb(Err(CalendarError::Failed(format!(
                    "failed to spawn calendar worker: {err}"
                ))));
            }
        }
        return;
    }
    #[allow(unreachable_code)]
    {
        let _ = range;
        callback(Err(CalendarError::Unsupported));
    }
}

#[cfg(all(target_os = "ios", feature = "calendar"))]
fn query_events_blocking(range: Range<i64>) -> Result<Vec<CalendarEvent>, CalendarError> {
    crate::platform::ios::calendar::query_events_blocking(range)
}

#[cfg(all(target_os = "android", feature = "calendar"))]
fn query_events_blocking(range: Range<i64>) -> Result<Vec<CalendarEvent>, CalendarError> {
    crate::platform::android::calendar_jni::query_events_blocking(range)
}
