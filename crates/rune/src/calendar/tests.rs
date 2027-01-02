use std::sync::{Arc, Mutex};

use super::plan::{
    ANDROID_ACCESS_ALLOWED, ANDROID_ACCESS_DENIED, ANDROID_ACCESS_NOT_DETERMINED,
    ANDROID_ACCESS_PROMPTED, ANDROID_CAL_ACCESS_CONTRIBUTOR, ANDROID_WIRE_ERROR, ANDROID_WIRE_OK,
    ANDROID_WIRE_PERMISSION_DENIED, ANDROID_WIRE_VERSION, EK_AUTH_NOT_DETERMINED,
    EK_AUTH_WRITE_ONLY, MAX_EVENTS, REQUEST_CODE_READ_CALENDAR, classify_android_calendar,
    decode_android_events_payload, event_overlaps_range, ios_usage_description_key,
    is_android_calendar_editable, is_valid_usage_description, map_android_access_status,
    map_android_event_status, map_ek_authorization_status, map_ek_calendar_type,
    map_ek_event_status, seconds_to_epoch_ms, should_advance_ios_all_day_end, should_prompt_ek,
    validate_range,
};
use super::{
    CalendarAccess, CalendarError, CalendarEvent, CalendarInfo, CalendarKind, EventStatus,
    MAX_QUERY_SPAN_MS, access, available, clear_headless_state, events, request_access,
    set_headless_access, set_headless_events, set_headless_request_result,
};

static TEST_LOCK: Mutex<()> = Mutex::new(());

struct WireRecord<'a> {
    id: &'a str,
    occurrence_ms: Option<i64>,
    title: &'a str,
    start_ms: i64,
    end_ms: i64,
    all_day: bool,
    raw_status: i32,
    cal_id: &'a str,
    cal_title: &'a str,
    cal_access_level: i32,
    cal_account_type: &'a str,
    cal_owner_account: &'a str,
    cal_name: &'a str,
}

fn push_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u32).to_be_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn encode_ok(records: &[WireRecord<'_>]) -> Vec<u8> {
    let mut buf = vec![ANDROID_WIRE_VERSION, ANDROID_WIRE_OK];
    buf.extend_from_slice(&(records.len() as u32).to_be_bytes());
    for r in records {
        push_str(&mut buf, r.id);
        buf.push(u8::from(r.occurrence_ms.is_some()));
        buf.extend_from_slice(&r.occurrence_ms.unwrap_or(0).to_be_bytes());
        push_str(&mut buf, r.title);
        buf.extend_from_slice(&r.start_ms.to_be_bytes());
        buf.extend_from_slice(&r.end_ms.to_be_bytes());
        buf.push(u8::from(r.all_day));
        buf.extend_from_slice(&r.raw_status.to_be_bytes());
        push_str(&mut buf, r.cal_id);
        push_str(&mut buf, r.cal_title);
        buf.extend_from_slice(&r.cal_access_level.to_be_bytes());
        push_str(&mut buf, r.cal_account_type);
        push_str(&mut buf, r.cal_owner_account);
        push_str(&mut buf, r.cal_name);
    }
    buf
}

#[test]
fn range_validation_and_overlap_semantics() {
    assert!(validate_range(&(100..100)).is_ok());
    assert!(validate_range(&(0..MAX_QUERY_SPAN_MS)).is_ok());
    #[allow(clippy::reversed_empty_ranges)]
    let inverted = 200..100;
    assert!(matches!(
        validate_range(&inverted),
        Err(CalendarError::InvalidRange(_))
    ));
    assert!(matches!(
        validate_range(&(0..(MAX_QUERY_SPAN_MS + 1))),
        Err(CalendarError::InvalidRange(_))
    ));
    assert!(matches!(
        validate_range(&(i64::MIN..i64::MAX)),
        Err(CalendarError::InvalidRange(_))
    ));

    // Half-open [100, 200)
    assert!(!event_overlaps_range(0, 100, &(100..200)));
    assert!(event_overlaps_range(0, 101, &(100..200)));
    assert!(event_overlaps_range(199, 300, &(100..200)));
    assert!(!event_overlaps_range(200, 300, &(100..200)));
    assert!(event_overlaps_range(50, 250, &(100..200)));
    // Zero-duration events
    assert!(event_overlaps_range(100, 100, &(100..200)));
    assert!(!event_overlaps_range(200, 200, &(100..200)));
    // Empty query range
    assert!(!event_overlaps_range(100, 200, &(100..100)));
}

#[test]
fn ios_eventkit_mappings_and_guards() {
    assert_eq!(map_ek_authorization_status(0), CalendarAccess::NotDetermined);
    assert_eq!(map_ek_authorization_status(1), CalendarAccess::Restricted);
    assert_eq!(map_ek_authorization_status(2), CalendarAccess::Denied);
    assert_eq!(map_ek_authorization_status(3), CalendarAccess::Allowed);
    assert_eq!(map_ek_authorization_status(4), CalendarAccess::Denied);
    assert_eq!(map_ek_authorization_status(99), CalendarAccess::Unsupported);

    assert!(should_prompt_ek(EK_AUTH_NOT_DETERMINED, true));
    assert!(should_prompt_ek(EK_AUTH_NOT_DETERMINED, false));
    assert!(should_prompt_ek(EK_AUTH_WRITE_ONLY, true));
    assert!(!should_prompt_ek(EK_AUTH_WRITE_ONLY, false));
    assert!(!should_prompt_ek(1, true));
    assert!(!should_prompt_ek(2, true));
    assert!(!should_prompt_ek(3, true));

    assert_eq!(
        ios_usage_description_key(true),
        "NSCalendarsFullAccessUsageDescription"
    );
    assert_eq!(
        ios_usage_description_key(false),
        "NSCalendarsUsageDescription"
    );
    assert!(!is_valid_usage_description(None));
    assert!(!is_valid_usage_description(Some("")));
    assert!(!is_valid_usage_description(Some("  \t\n ")));
    assert!(is_valid_usage_description(Some("Show today's schedule.")));

    assert_eq!(map_ek_event_status(0), EventStatus::None);
    assert_eq!(map_ek_event_status(1), EventStatus::Confirmed);
    assert_eq!(map_ek_event_status(2), EventStatus::Tentative);
    assert_eq!(map_ek_event_status(3), EventStatus::Cancelled);
    assert!(EventStatus::Cancelled.is_cancelled());
    assert!(!EventStatus::Confirmed.is_cancelled());

    assert_eq!(map_ek_calendar_type(0), CalendarKind::Regular);
    assert_eq!(map_ek_calendar_type(1), CalendarKind::Regular);
    assert_eq!(map_ek_calendar_type(2), CalendarKind::Regular);
    assert_eq!(map_ek_calendar_type(3), CalendarKind::Subscribed);
    assert_eq!(map_ek_calendar_type(4), CalendarKind::Birthday);
    assert_eq!(map_ek_calendar_type(7), CalendarKind::Other);

    let day = 86_400_000;
    // Standard EventKit single-day all-day event: 00:00:00 ..= 23:59:59.
    assert!(should_advance_ios_all_day_end(0, day - 1_000, 0));
    // Multi-day inclusive end: day 0 00:00:00 ..= day 2 23:59:59.
    assert!(should_advance_ios_all_day_end(0, 3 * day - 1_000, 2 * day));
    // Already-exclusive midnight end: day 0 00:00:00 .. day 1 00:00:00.
    assert!(!should_advance_ios_all_day_end(0, day, day));
    // Degenerate zero-length all-day event: advance to 1 day.
    assert!(should_advance_ios_all_day_end(0, 0, 0));

    assert_eq!(seconds_to_epoch_ms(1_700_000_000.5), Some(1_700_000_000_500));
    assert_eq!(seconds_to_epoch_ms(f64::NAN), None);
    assert_eq!(seconds_to_epoch_ms(f64::INFINITY), None);
    assert_eq!(seconds_to_epoch_ms(1e30), None);
}

#[test]
fn android_mappings_and_calendar_classification() {
    assert_eq!(
        map_android_access_status(ANDROID_ACCESS_NOT_DETERMINED),
        CalendarAccess::NotDetermined
    );
    assert_eq!(
        map_android_access_status(ANDROID_ACCESS_ALLOWED),
        CalendarAccess::Allowed
    );
    assert_eq!(
        map_android_access_status(ANDROID_ACCESS_DENIED),
        CalendarAccess::Denied
    );
    assert_eq!(
        map_android_access_status(ANDROID_ACCESS_PROMPTED),
        CalendarAccess::Unsupported
    );

    // Android STATUS codes differ from EventKit (0 = tentative, 1 = confirmed, 2 = canceled).
    assert_eq!(map_android_event_status(None), EventStatus::None);
    assert_eq!(map_android_event_status(Some(0)), EventStatus::Tentative);
    assert_eq!(map_android_event_status(Some(1)), EventStatus::Confirmed);
    assert_eq!(map_android_event_status(Some(2)), EventStatus::Cancelled);
    assert_eq!(map_android_event_status(Some(9)), EventStatus::None);

    assert!(!is_android_calendar_editable(200)); // CAL_ACCESS_READ
    assert!(!is_android_calendar_editable(ANDROID_CAL_ACCESS_CONTRIBUTOR - 1));
    assert!(is_android_calendar_editable(ANDROID_CAL_ACCESS_CONTRIBUTOR));
    assert!(is_android_calendar_editable(700)); // CAL_ACCESS_OWNER

    assert_eq!(
        classify_android_calendar(true, "com.google", "me@example.com", "Birthdays"),
        CalendarKind::Regular
    );
    assert_eq!(
        classify_android_calendar(
            false,
            "com.google",
            "addressbook#contacts@group.v.calendar.google.com",
            "Contacts"
        ),
        CalendarKind::Birthday
    );
    assert_eq!(
        classify_android_calendar(
            false,
            "com.google",
            "en.australian#holiday@group.v.calendar.google.com",
            "Holidays in Australia"
        ),
        CalendarKind::Subscribed
    );
    assert_eq!(
        classify_android_calendar(false, "at.bitfire.icsdroid", "https://example.com/a.ics", "Feed"),
        CalendarKind::Subscribed
    );
    // Shared read-only team calendar (`@group.calendar.google.com`, no `.v.`) stays `Other`.
    assert_eq!(
        classify_android_calendar(
            false,
            "com.google",
            "team123@group.calendar.google.com",
            "Team"
        ),
        CalendarKind::Other
    );
}

#[test]
fn android_wire_decoder_parses_filters_sorts_and_rejects_malformed() {
    let payload = encode_ok(&[
        WireRecord {
            id: "42",
            occurrence_ms: Some(1_000),
            title: "Moved standup",
            start_ms: 2_000,
            end_ms: 3_000,
            all_day: false,
            raw_status: 1,
            cal_id: "1",
            cal_title: "Work",
            cal_access_level: 700,
            cal_account_type: "com.google",
            cal_owner_account: "me@example.com",
            cal_name: "Work",
        },
        WireRecord {
            id: "99",
            occurrence_ms: None,
            title: "Outside window",
            start_ms: 10_000,
            end_ms: 11_000,
            all_day: false,
            raw_status: 1,
            cal_id: "1",
            cal_title: "Work",
            cal_access_level: 700,
            cal_account_type: "com.google",
            cal_owner_account: "me@example.com",
            cal_name: "Work",
        },
        WireRecord {
            id: "7",
            occurrence_ms: None,
            title: "Public Holiday",
            start_ms: 0,
            end_ms: 5_000,
            all_day: true,
            raw_status: 2,
            cal_id: "2",
            cal_title: "Holidays",
            cal_access_level: 200,
            cal_account_type: "com.google",
            cal_owner_account: "en.usa#holiday@group.v.calendar.google.com",
            cal_name: "Holidays",
        },
    ]);

    let decoded = decode_android_events_payload(&payload, &(0..5_000)).expect("valid payload");
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[0].id, "7");
    assert!(decoded[0].all_day);
    assert_eq!(decoded[0].occurrence_ms, None);
    assert_eq!(decoded[0].status, EventStatus::Cancelled);
    assert!(!decoded[0].calendar.editable);
    assert!(decoded[0].calendar.is_subscribed());
    assert!(!decoded[0].calendar.is_birthday());

    assert_eq!(decoded[1].id, "42");
    assert_eq!(decoded[1].occurrence_ms, Some(1_000));
    assert_eq!(decoded[1].start_ms, 2_000);
    assert_eq!(decoded[1].status, EventStatus::Confirmed);
    assert!(decoded[1].calendar.editable);
    assert_eq!(decoded[1].calendar.kind, CalendarKind::Regular);

    // Permission denied
    assert_eq!(
        decode_android_events_payload(&[ANDROID_WIRE_VERSION, ANDROID_WIRE_PERMISSION_DENIED], &(0..10)),
        Err(CalendarError::PermissionDenied(CalendarAccess::Denied))
    );

    // Error status with message
    let mut err_buf = vec![ANDROID_WIRE_VERSION, ANDROID_WIRE_ERROR];
    push_str(&mut err_buf, "provider crashed");
    assert_eq!(
        decode_android_events_payload(&err_buf, &(0..10)),
        Err(CalendarError::Failed("provider crashed".to_owned()))
    );

    // Bad version, unknown status, truncated, oversized count, trailing byte, invalid UTF-8
    assert!(decode_android_events_payload(&[99, ANDROID_WIRE_OK, 0, 0, 0, 0], &(0..10)).is_err());
    assert!(decode_android_events_payload(&[ANDROID_WIRE_VERSION, 77], &(0..10)).is_err());
    assert!(decode_android_events_payload(&payload[..payload.len() - 1], &(0..5_000)).is_err());
    let mut trailing = payload.clone();
    trailing.push(0);
    assert!(decode_android_events_payload(&trailing, &(0..5_000)).is_err());

    let mut huge = vec![ANDROID_WIRE_VERSION, ANDROID_WIRE_OK];
    huge.extend_from_slice(&((MAX_EVENTS as u32) + 1).to_be_bytes());
    assert!(decode_android_events_payload(&huge, &(0..10)).is_err());

    let mut bad_utf8 = vec![ANDROID_WIRE_VERSION, ANDROID_WIRE_ERROR];
    bad_utf8.extend_from_slice(&1u32.to_be_bytes());
    bad_utf8.push(0xFF);
    assert!(decode_android_events_payload(&bad_utf8, &(0..10)).is_err());
}

#[test]
fn headless_mode_and_unsupported_default() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_headless_state();

    assert_eq!(
        available(),
        cfg!(all(
            any(target_os = "ios", target_os = "android"),
            feature = "calendar"
        ))
    );

    assert_eq!(access(), CalendarAccess::Unsupported);
    assert!(!access().is_allowed());
    assert!(!access().is_supported());

    let got_err = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&got_err);
    events(0..1_000, move |r| *slot.lock().unwrap() = Some(r));
    assert_eq!(*got_err.lock().unwrap(), Some(Err(CalendarError::Unsupported)));

    // Denied/NotDetermined blocks reads with PermissionDenied.
    set_headless_access(CalendarAccess::NotDetermined);
    set_headless_request_result(CalendarAccess::Allowed);
    assert_eq!(access(), CalendarAccess::NotDetermined);

    let slot = Arc::clone(&got_err);
    events(0..1_000, move |r| *slot.lock().unwrap() = Some(r));
    assert_eq!(
        *got_err.lock().unwrap(),
        Some(Err(CalendarError::PermissionDenied(
            CalendarAccess::NotDetermined
        )))
    );

    // request_access transitions and persists the configured result.
    let got_access = Arc::new(Mutex::new(None));
    let a_slot = Arc::clone(&got_access);
    request_access(move |a| *a_slot.lock().unwrap() = Some(a));
    assert_eq!(*got_access.lock().unwrap(), Some(CalendarAccess::Allowed));
    assert!(access().is_allowed());

    let work = CalendarInfo::new("cal-1", "Work", true, CalendarKind::Regular);
    let bday = CalendarInfo::new("cal-2", "Birthdays", false, CalendarKind::Birthday);
    assert!(bday.is_birthday());
    set_headless_events(vec![
        CalendarEvent::new("b", "Lunch", 500, 700, work.clone()).status(EventStatus::Confirmed),
        CalendarEvent::new("a", "Ada's birthday", 0, 1_000, bday)
            .all_day(true)
            .occurrence_ms(Some(0)),
        CalendarEvent::new("c", "Tomorrow", 1_000, 2_000, work),
    ]);

    let slot = Arc::clone(&got_err);
    events(0..1_000, move |r| *slot.lock().unwrap() = Some(r));
    let list = got_err.lock().unwrap().clone().unwrap().unwrap();
    assert_eq!(list.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);

    // Empty range returns Ok(empty); inverted range returns InvalidRange.
    let slot = Arc::clone(&got_err);
    events(500..500, move |r| *slot.lock().unwrap() = Some(r));
    assert_eq!(*got_err.lock().unwrap(), Some(Ok(Vec::new())));

    let slot = Arc::clone(&got_err);
    #[allow(clippy::reversed_empty_ranges)]
    let inverted = 500..400;
    events(inverted, move |r| *slot.lock().unwrap() = Some(r));
    assert!(matches!(
        *got_err.lock().unwrap(),
        Some(Err(CalendarError::InvalidRange(_)))
    ));

    clear_headless_state();
    assert_eq!(access(), CalendarAccess::Unsupported);
}

#[test]
fn opt_in_feature_and_android_bridge_contract() {
    let cargo_toml = include_str!("../../Cargo.toml");
    let default_line = cargo_toml
        .lines()
        .find(|l| l.starts_with("default = ["))
        .expect("default feature list");
    assert!(
        !default_line.contains("\"calendar\""),
        "calendar feature must remain opt-in (off by default)"
    );
    assert!(cargo_toml.contains("calendar = [\"full-runtime\"]"));

    let activity_src = include_str!("../../android/src/main/java/dev/rune/RuneActivity.kt");
    let view_src = include_str!("../../android/src/main/java/dev/rune/RuneView.kt");
    let cal_kt = include_str!("../../android/src/main/java/dev/rune/RuneCalendar.kt");
    let host_jni = include_str!("../platform/android/host/jni.rs");
    let cal_jni = include_str!("../platform/android/calendar_jni.rs");

    assert_eq!(REQUEST_CODE_READ_CALENDAR, 0x5269);
    assert!(activity_src.contains("const val REQUEST_CODE_READ_CALENDAR: Int = 0x5269"));
    assert!(activity_src.contains("requestCode == REQUEST_CODE_READ_CALENDAR"));
    assert!(view_src.contains("const val REQUEST_CODE_READ_CALENDAR: Int = 0x5269"));
    assert!(view_src.contains("fun getCalendar(): RuneCalendar = calendarBridge"));
    assert!(view_src.contains(
        "private external fun nativeCalendarPermissionsResult(requestCode: Int, granted: Boolean): Boolean"
    ));
    assert!(!cal_kt.contains("import androidx."));
    assert!(cal_kt.contains("CalendarContract.Instances.CONTENT_URI"));
    assert!(cal_kt.contains("catch (_: SecurityException)"));
    assert!(host_jni.contains("methods.extend(calendar_jni::native_methods());"));
    assert!(cal_jni.contains(r#"c"nativeCalendarPermissionsResult""#));
    assert!(cal_jni.contains(r#"c"(IZ)Z""#));
}
