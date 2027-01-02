//! Opt-in iOS system calendar reader (`EKEventStore` in `EventKit`).
//!
//! Compiled and linked only when `rune`'s `calendar` Cargo feature is enabled so default builds
//! never link `EventKit.framework`. Uses only public EventKit and Foundation APIs.

#![allow(unsafe_code)]

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Mutex, OnceLock};

use rune_objc::foundation::NSBundle;
use rune_objc::{
    AnyObject, BOOL, Class, NSInteger, NSString, NSUInteger, RcBlock, Retained, autoreleasepool,
    from_objc_bool, lookup_class, msg_send, sel,
};

use crate::calendar::plan::{
    MAX_EVENTS, event_overlaps_range, ios_usage_description_key, is_valid_usage_description,
    map_ek_authorization_status, map_ek_calendar_type, map_ek_event_status, seconds_to_epoch_ms,
    should_advance_ios_all_day_end, should_prompt_ek, sort_events,
};
use crate::calendar::{CalendarAccess, CalendarError, CalendarEvent, CalendarInfo, CalendarKind};

#[link(name = "EventKit", kind = "framework")]
unsafe extern "C" {
    // Public EventKit constant (iOS 4.0+) referenced so the linker retains `EventKit.framework`
    // even under `-dead_strip_dylibs` when `EKEventStore` is looked up dynamically.
    static EKEventStoreChangedNotification: *const AnyObject;
}

/// `EKEntityTypeEvent`.
const EK_ENTITY_TYPE_EVENT: NSUInteger = 0;
/// `NSCalendarUnitDay` (`kCFCalendarUnitDay`, `1 << 4`).
const NS_CALENDAR_UNIT_DAY: NSUInteger = 1 << 4;
/// Fallback length of one day in milliseconds when `NSCalendar` cannot advance a date.
const DAY_MS: i64 = 86_400 * 1_000;

type AccessCallback = Box<dyn FnOnce(CalendarAccess) + Send>;

struct EventStoreHandle(*mut AnyObject);

// SAFETY: `EKEventStore` is retained once for the process lifetime and is documented by Apple as
// safe to call concurrently from background queues/threads for fetching events and requesting
// access.
unsafe impl Send for EventStoreHandle {}
// SAFETY: `EKEventStore` is thread-safe for concurrent reads and access requests across threads,
// and the retained pointer is never mutated or released after initialization.
unsafe impl Sync for EventStoreHandle {}

fn event_store_class() -> Option<&'static Class> {
    // Keep a live reference to a public EventKit symbol so `EventKit.framework` is loaded.
    let _ = std::hint::black_box(&raw const EKEventStoreChangedNotification);
    lookup_class(c"EKEventStore")
}

fn shared_event_store() -> Option<*mut AnyObject> {
    static STORE: OnceLock<Option<EventStoreHandle>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            let cls = event_store_class()?;
            autoreleasepool(|| {
                // SAFETY: `[[EKEventStore alloc] init]` returns a +1 owned `EKEventStore *` (or
                // null on failure), which we keep alive for the lifetime of the process.
                unsafe {
                    let alloc: *mut AnyObject = msg_send![cls, alloc];
                    if alloc.is_null() {
                        return None;
                    }
                    let store: *mut AnyObject = msg_send![alloc, init];
                    if store.is_null() {
                        return None;
                    }
                    Some(EventStoreHandle(store))
                }
            })
        })
        .as_ref()
        .map(|h| h.0)
}

fn raw_authorization_status() -> Option<isize> {
    let cls = event_store_class()?;
    Some(autoreleasepool(|| {
        // SAFETY: `+[EKEventStore authorizationStatusForEntityType:]` is a public, non-prompting
        // class method taking `EKEntityType` (`NSUInteger`) and returning `EKAuthorizationStatus`.
        let raw: NSInteger =
            unsafe { msg_send![cls, authorizationStatusForEntityType: EK_ENTITY_TYPE_EVENT] };
        raw
    }))
}

fn has_usage_description(key: &str) -> bool {
    let Some(bundle_cls) = lookup_class(c"NSBundle") else {
        return false;
    };
    autoreleasepool(|| {
        // SAFETY: `+[NSBundle mainBundle]` returns null or the process-lifetime singleton.
        let raw: *mut NSBundle = unsafe { msg_send![bundle_cls, mainBundle] };
        // SAFETY: `raw` is null or the live `NSBundle` singleton.
        let Some(bundle) = (unsafe { Retained::retain_raw(raw) }) else {
            return true;
        };
        if !bundle.bundle_path().to_string_utf8().ends_with(".app") {
            return true;
        }
        let Some(value) = bundle.object_for_info_dictionary_key(&NSString::from_str(key)) else {
            return false;
        };
        let Some(ns_string_cls) = lookup_class(c"NSString") else {
            return false;
        };
        // SAFETY: `value` is a live retained Objective-C object and `ns_string_cls` is `NSString`.
        let is_string: BOOL = unsafe { msg_send![&*value, isKindOfClass: ns_string_cls] };
        if !from_objc_bool(is_string) {
            return false;
        }
        // SAFETY: `value` is non-null and verified to be an `NSString` above.
        let text = unsafe { NSString::read_ptr(value.as_ptr().cast_const()) };
        is_valid_usage_description(Some(text.as_str()))
    })
}

/// Reads the current `EKEventStore` authorization status without prompting.
pub(crate) fn access() -> CalendarAccess {
    raw_authorization_status()
        .map(map_ek_authorization_status)
        .unwrap_or(CalendarAccess::Unsupported)
}

/// Requests full read access to calendar events using `requestFullAccessToEventsWithCompletion:`
/// on iOS 17+ and `requestAccessToEntityType:completion:` on iOS 15–16.
pub(crate) fn request_access(callback: AccessCallback) {
    let Some(raw) = raw_authorization_status() else {
        callback(CalendarAccess::Unsupported);
        return;
    };
    let Some(store) = shared_event_store() else {
        callback(CalendarAccess::Unsupported);
        return;
    };
    let supports_full_access = autoreleasepool(|| {
        // SAFETY: `store` is a live `EKEventStore` retained for the process lifetime.
        let ok: BOOL = unsafe {
            msg_send![
                store,
                respondsToSelector: sel!(requestFullAccessToEventsWithCompletion:)
            ]
        };
        from_objc_bool(ok)
    });
    if !should_prompt_ek(raw, supports_full_access) {
        callback(map_ek_authorization_status(raw));
        return;
    }
    let key = ios_usage_description_key(supports_full_access);
    if !has_usage_description(key) {
        callback(CalendarAccess::Denied);
        return;
    }

    let slot = Mutex::new(Some(callback));
    let block: RcBlock<dyn Fn(BOOL, *mut AnyObject) + 'static> =
        RcBlock::new(move |granted: BOOL, _error: *mut AnyObject| {
            let cb = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(cb) = cb {
                let status = if from_objc_bool(granted) {
                    CalendarAccess::Allowed
                } else {
                    match access() {
                        CalendarAccess::NotDetermined => CalendarAccess::Denied,
                        other => other,
                    }
                };
                catch_unwind(AssertUnwindSafe(move || cb(status))).ok();
            }
        });

    autoreleasepool(|| {
        if supports_full_access {
            // SAFETY: `store` is a live `EKEventStore` verified to respond to
            // `requestFullAccessToEventsWithCompletion:`, and `block` is a `'static` completion
            // block copied by EventKit.
            unsafe {
                let (): () =
                    msg_send![store, requestFullAccessToEventsWithCompletion: block.as_ptr()];
            }
        } else {
            // SAFETY: `store` is a live `EKEventStore` on iOS 15–16 and `block` is a `'static`
            // completion block copied by EventKit.
            unsafe {
                let (): () = msg_send![
                    store,
                    requestAccessToEntityType: EK_ENTITY_TYPE_EVENT,
                    completion: block.as_ptr()
                ];
            }
        }
    });
}

/// # Safety
/// `ptr` must be null or a live `NSString *` inside an active autorelease pool.
unsafe fn read_opt_nsstring(ptr: *mut AnyObject) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `ptr` is a live `NSString *`.
    Some(unsafe { NSString::read_ptr(ptr.cast_const()) })
}

/// # Safety
/// `date` must be null or a live `NSDate *` inside an active autorelease pool.
unsafe fn nsdate_to_epoch_ms(date: *mut AnyObject) -> Option<i64> {
    if date.is_null() {
        return None;
    }
    // SAFETY: `-[NSDate timeIntervalSince1970]` returns `NSTimeInterval` (`f64`).
    let secs: f64 = unsafe { msg_send![date, timeIntervalSince1970] };
    seconds_to_epoch_ms(secs)
}

/// # Safety
/// `ns_cal` must be null or a live `NSCalendar *`, and `date` must be a live `NSDate *`.
unsafe fn start_of_day(ns_cal: *mut AnyObject, date: *mut AnyObject) -> *mut AnyObject {
    if ns_cal.is_null() || date.is_null() {
        return date;
    }
    // SAFETY: `-[NSCalendar startOfDayForDate:]` returns an autoreleased `NSDate *`.
    let out: *mut AnyObject = unsafe { msg_send![ns_cal, startOfDayForDate: date] };
    if out.is_null() { date } else { out }
}

/// # Safety
/// `ns_cal` must be null or a live `NSCalendar *`, and `date` must be a live `NSDate *`.
unsafe fn add_one_day_ms(
    ns_cal: *mut AnyObject,
    date: *mut AnyObject,
    fallback_base_ms: i64,
) -> i64 {
    if !ns_cal.is_null() && !date.is_null() {
        // SAFETY: `-[NSCalendar dateByAddingUnit:value:toDate:options:]` returns a nullable
        // autoreleased `NSDate *`.
        let next: *mut AnyObject = unsafe {
            msg_send![
                ns_cal,
                dateByAddingUnit: NS_CALENDAR_UNIT_DAY,
                value: 1isize,
                toDate: date,
                options: 0usize
            ]
        };
        // SAFETY: `next` is null or an autoreleased `NSDate *`.
        if let Some(ms) = unsafe { nsdate_to_epoch_ms(next) } {
            return ms;
        }
    }
    fallback_base_ms.saturating_add(DAY_MS)
}

/// Queries `EKEventStore` synchronously on a background worker thread.
pub(crate) fn query_events_blocking(range: Range<i64>) -> Result<Vec<CalendarEvent>, CalendarError> {
    match access() {
        CalendarAccess::Allowed => {}
        CalendarAccess::Unsupported => return Err(CalendarError::Unsupported),
        other => return Err(CalendarError::PermissionDenied(other)),
    }
    let Some(store) = shared_event_store() else {
        return Err(CalendarError::Unsupported);
    };
    let Some(date_cls) = lookup_class(c"NSDate") else {
        return Err(CalendarError::Failed("NSDate class unavailable".to_owned()));
    };

    autoreleasepool(|| {
        let start_secs = (range.start as f64) / 1000.0;
        let end_secs = (range.end as f64) / 1000.0;
        if !start_secs.is_finite() || !end_secs.is_finite() {
            return Err(CalendarError::InvalidRange(
                "range bounds are not representable as NSDate".to_owned(),
            ));
        }
        // SAFETY: `+[NSDate dateWithTimeIntervalSince1970:]` returns an autoreleased `NSDate *`.
        let (start_date, end_date): (*mut AnyObject, *mut AnyObject) = unsafe {
            (
                msg_send![date_cls, dateWithTimeIntervalSince1970: start_secs],
                msg_send![date_cls, dateWithTimeIntervalSince1970: end_secs],
            )
        };
        if start_date.is_null() || end_date.is_null() {
            return Err(CalendarError::Failed(
                "failed to allocate NSDate query bounds".to_owned(),
            ));
        }
        let nil_calendars: *mut AnyObject = ptr::null_mut();
        // SAFETY: `store` is a live `EKEventStore`; `start_date` and `end_date` are live `NSDate`s;
        // `nil` selects all calendars in the event store.
        let predicate: *mut AnyObject = unsafe {
            msg_send![
                store,
                predicateForEventsWithStartDate: start_date,
                endDate: end_date,
                calendars: nil_calendars
            ]
        };
        if predicate.is_null() {
            return Err(CalendarError::Failed(
                "EventKit returned a null event predicate".to_owned(),
            ));
        }
        // SAFETY: `-[EKEventStore eventsMatchingPredicate:]` returns an autoreleased (nullable)
        // `NSArray<EKEvent *> *` with recurring events expanded.
        let array: *mut AnyObject = unsafe { msg_send![store, eventsMatchingPredicate: predicate] };
        if array.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: `array` is a live `NSArray`.
        let count: NSUInteger = unsafe { msg_send![array, count] };
        let limit = count.min(MAX_EVENTS);
        let ns_cal: *mut AnyObject = lookup_class(c"NSCalendar")
            // SAFETY: `+[NSCalendar currentCalendar]` returns an autoreleased `NSCalendar *`.
            .map(|cls| unsafe { msg_send![cls, currentCalendar] })
            .unwrap_or(ptr::null_mut());

        let mut out = Vec::with_capacity(limit);
        for index in 0..limit {
            let parsed = autoreleasepool(|| {
                // SAFETY: `index < count` on the live `NSArray<EKEvent *>`.
                let ev: *mut AnyObject = unsafe { msg_send![array, objectAtIndex: index] };
                if ev.is_null() {
                    return None;
                }
                // SAFETY: `ev` is a live `EKEvent *` and `ns_cal` is null or a live `NSCalendar *`.
                unsafe { read_ek_event(ev, ns_cal) }
            });
            if let Some(event) = parsed
                && event_overlaps_range(event.start_ms, event.end_ms, &range)
            {
                out.push(event);
            }
        }
        sort_events(&mut out);
        Ok(out)
    })
}

/// # Safety
/// `ev` must be a live `EKEvent *` and `ns_cal` must be null or a live `NSCalendar *`, called
/// inside an active autorelease pool.
unsafe fn read_ek_event(ev: *mut AnyObject, ns_cal: *mut AnyObject) -> Option<CalendarEvent> {
    // SAFETY: all selectors below are public `EKEvent`, `EKCalendarItem`, and `EKCalendar`
    // getters invoked on live objects inside an active autorelease pool.
    unsafe {
        let raw_start: *mut AnyObject = msg_send![ev, startDate];
        let raw_end: *mut AnyObject = msg_send![ev, endDate];
        let all_day = from_objc_bool(msg_send![ev, isAllDay]);

        let (start_ms, end_ms) = if all_day {
            let start_day = start_of_day(ns_cal, raw_start);
            let start_ms = nsdate_to_epoch_ms(start_day)?;
            let raw_end_ms = nsdate_to_epoch_ms(raw_end).unwrap_or(start_ms);
            let end_day = if raw_end.is_null() {
                start_day
            } else {
                start_of_day(ns_cal, raw_end)
            };
            let end_day_ms = nsdate_to_epoch_ms(end_day).unwrap_or(start_ms);
            let end_ms = if should_advance_ios_all_day_end(start_ms, raw_end_ms, end_day_ms) {
                add_one_day_ms(ns_cal, end_day, end_day_ms)
            } else {
                end_day_ms
            };
            (start_ms, end_ms.max(start_ms))
        } else {
            let start_ms = nsdate_to_epoch_ms(raw_start)?;
            let end_ms = nsdate_to_epoch_ms(raw_end).unwrap_or(start_ms).max(start_ms);
            (start_ms, end_ms)
        };

        let id_ptr: *mut AnyObject = msg_send![ev, eventIdentifier];
        let id = read_opt_nsstring(id_ptr)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let item_id: *mut AnyObject = msg_send![ev, calendarItemIdentifier];
                read_opt_nsstring(item_id)
            })
            .unwrap_or_default();

        let title_ptr: *mut AnyObject = msg_send![ev, title];
        let title = read_opt_nsstring(title_ptr).unwrap_or_default();

        let has_rules = from_objc_bool(msg_send![ev, hasRecurrenceRules]);
        let is_detached = from_objc_bool(msg_send![ev, isDetached]);
        let occurrence_ms = if has_rules || is_detached {
            let occ_ptr: *mut AnyObject = msg_send![ev, occurrenceDate];
            if occ_ptr.is_null() {
                None
            } else if all_day {
                nsdate_to_epoch_ms(start_of_day(ns_cal, occ_ptr))
            } else {
                nsdate_to_epoch_ms(occ_ptr)
            }
        } else {
            None
        };

        let raw_status: NSInteger = msg_send![ev, status];
        let status = map_ek_event_status(raw_status);

        let cal_ptr: *mut AnyObject = msg_send![ev, calendar];
        let calendar = if cal_ptr.is_null() {
            CalendarInfo::new("", "", false, CalendarKind::Other)
        } else {
            let cal_id = read_opt_nsstring(msg_send![cal_ptr, calendarIdentifier]).unwrap_or_default();
            let cal_title = read_opt_nsstring(msg_send![cal_ptr, title]).unwrap_or_default();
            let editable = from_objc_bool(msg_send![cal_ptr, allowsContentModifications]);
            let raw_type: NSInteger = msg_send![cal_ptr, type];
            CalendarInfo::new(cal_id, cal_title, editable, map_ek_calendar_type(raw_type))
        };

        Some(CalendarEvent {
            id,
            occurrence_ms,
            title,
            start_ms,
            end_ms,
            all_day,
            status,
            calendar,
        })
    }
}
