#![allow(clippy::disallowed_methods)]

use std::collections::HashSet;

use rune_time::{
    CivilDateTime, CivilError, Duration, Instant, MAX_RFC3339_LEN, MAX_RFC3339_UTC_LEN,
    SecondsFormat, SystemTime, SystemTimeError, UNIX_EPOCH, civil_from_days, days_from_civil,
    days_in_month, format_rfc3339, format_rfc3339_into, format_rfc3339_into_with,
    format_rfc3339_utc_into, format_rfc3339_utc_into_with, format_rfc3339_with, is_leap_year,
    parse_rfc3339,
};

#[test]
fn instant_monotonicity_arithmetic_and_traits() {
    let t0 = Instant::now();
    let t1 = Instant::now();
    assert!(t1 >= t0);
    assert!(t1.checked_duration_since(t0).is_some());
    assert_eq!(t1.duration_since(t0), t1 - t0);
    let _elapsed = t0.elapsed();

    let delta = Duration::from_millis(250);
    let later = t0.checked_add(delta).expect("t0 + 250ms fits");
    assert_eq!(later, t0 + delta);
    assert_eq!(later - t0, delta);
    assert_eq!(later.checked_duration_since(t0), Some(delta));
    assert_eq!(t0.checked_duration_since(later), None);
    assert_eq!(t0.saturating_duration_since(later), Duration::ZERO);
    assert_eq!(t0.duration_since(later), Duration::ZERO);
    assert_eq!(t0 - later, Duration::ZERO);
    assert_eq!(later.checked_sub(delta), Some(t0));
    assert_eq!(later - delta, t0);
    assert_eq!(later.checked_add(Duration::MAX), None);
    assert_eq!(t0.checked_sub(Duration::MAX), None);

    let mut cur = t0;
    cur += delta;
    assert_eq!(cur, later);
    cur -= delta;
    assert_eq!(cur, t0);

    assert!(t0 < later);
    let mut set = HashSet::new();
    assert!(set.insert(t0));
    assert!(!set.insert(cur));
    assert!(set.insert(later));
}

#[test]
fn system_time_unix_epoch_and_arithmetic() {
    assert_eq!(SystemTime::UNIX_EPOCH, UNIX_EPOCH);
    let now = SystemTime::now();
    assert!(now.duration_since(UNIX_EPOCH).is_ok());

    // 100 ns-aligned sub-second value stays exact across Windows FILETIME (100 ns) and Unix/Wasm.
    let post = UNIX_EPOCH + Duration::new(1_797_379_200, 123_456_700);
    assert_eq!(
        post.duration_since(UNIX_EPOCH).unwrap(),
        Duration::new(1_797_379_200, 123_456_700),
    );
    assert_eq!(
        post.checked_sub(Duration::new(1_797_379_200, 123_456_700)),
        Some(UNIX_EPOCH),
    );

    let pre = UNIX_EPOCH - Duration::new(60, 500_000_000);
    let err: SystemTimeError = pre.duration_since(UNIX_EPOCH).unwrap_err();
    assert_eq!(err.duration(), Duration::new(60, 500_000_000));
    assert!(!err.to_string().is_empty());
    assert!(pre < UNIX_EPOCH);
    assert!(UNIX_EPOCH < post);

    let mut cur = UNIX_EPOCH;
    cur += Duration::from_secs(10);
    cur -= Duration::from_secs(10);
    assert_eq!(cur, UNIX_EPOCH);

    assert!(post.checked_add(Duration::MAX).is_none());
    assert!(pre.checked_sub(Duration::MAX).is_none());

    let mut set = HashSet::new();
    assert!(set.insert(UNIX_EPOCH));
    assert!(set.insert(pre));
    assert!(set.insert(post));
}

#[test]
fn hinnant_calendar_round_trips_key_dates_and_full_era() {
    let cases = [
        (0, 1, 1, -719_528),
        (1969, 12, 31, -1),
        (1970, 1, 1, 0),
        (2000, 2, 29, 11_016),
        (2024, 2, 29, 19_782),
        (2026, 12, 16, 20_803),
        (2100, 2, 28, 47_540),
        (2100, 3, 1, 47_541),
        (9999, 12, 31, 2_932_896),
    ];
    for (year, month, day, expected_days) in cases {
        assert_eq!(days_from_civil(year, month, day), expected_days);
        assert_eq!(civil_from_days(expected_days), (year, month, day));
    }

    // Verify a complete 400-year Gregorian cycle (146,097 consecutive days).
    for days in -1_000..(146_097 - 1_000) {
        let (y, m, d) = civil_from_days(days);
        assert!(d >= 1 && d <= days_in_month(y, m));
        assert_eq!(days_from_civil(y, m, d), days);
    }

    assert!(is_leap_year(0));
    assert!(is_leap_year(2000));
    assert!(is_leap_year(2024));
    assert!(!is_leap_year(1900));
    assert!(!is_leap_year(2025));
    assert!(!is_leap_year(2026));
    assert!(!is_leap_year(2100));
    assert_eq!(days_in_month(2000, 2), 29);
    assert_eq!(days_in_month(2025, 2), 28);
    assert_eq!(days_in_month(2100, 2), 28);
    assert_eq!(days_in_month(2026, 0), 0);
    assert_eq!(days_in_month(2026, 13), 0);
}

#[test]
fn civil_date_time_rfc3339_round_trip_and_system_time() {
    let cases = [
        ("1970-01-01T00:00:00Z", 0_i64, 0_u32),
        ("1969-12-31T00:00:00Z", -86_400, 0),
        ("1969-12-31T23:59:59.5Z", -1, 500_000_000),
        ("2000-02-29T12:34:56Z", 951_827_696, 0),
        ("2026-12-16T00:00:00Z", 1_797_379_200, 0),
        ("2026-12-16T00:00:00.1234567Z", 1_797_379_200, 123_456_700),
        ("2100-03-01T00:00:00Z", 4_107_542_400, 0),
        ("9999-12-31T23:59:59Z", 253_402_300_799, 0),
    ];

    for (text, expected_secs, expected_ns) in cases {
        let dt = parse_rfc3339(text).unwrap_or_else(|e| panic!("failed to parse {text}: {e}"));
        assert_eq!(text.parse::<CivilDateTime>(), Ok(dt));
        assert_eq!(dt.offset_secs, 0);
        assert_eq!(dt.nanosecond, expected_ns);
        assert_eq!(dt.to_unix_secs(), Ok(expected_secs));
        assert_eq!(format_rfc3339(dt).as_deref(), Ok(text));

        let mut utc_buf = [0_u8; 32];
        let formatted_utc = format_rfc3339_utc_into(dt, &mut utc_buf).unwrap();
        assert_eq!(formatted_utc, text);
        assert!(formatted_utc.len() <= MAX_RFC3339_UTC_LEN);

        let from_ts = CivilDateTime::from_unix_timestamp(expected_secs, expected_ns).unwrap();
        assert_eq!(from_ts, dt);

        let sys = dt.to_system_time().unwrap();
        assert_eq!(CivilDateTime::from_system_time(sys), Ok(dt));
    }

    // Sub-100 ns precision is preserved in CivilDateTime/RFC 3339 on all platforms; SystemTime
    // truncates to 100 ns ticks on Windows FILETIME and preserves nanoseconds elsewhere.
    let sub100 = parse_rfc3339("2026-12-16T00:00:00.123456789Z").unwrap();
    assert_eq!(sub100.nanosecond, 123_456_789);
    assert_eq!(format_rfc3339(sub100).as_deref(), Ok("2026-12-16T00:00:00.123456789Z"));
    assert_eq!(CivilDateTime::from_unix_timestamp(1_797_379_200, 123_456_789), Ok(sub100));
    let round = CivilDateTime::from_system_time(sub100.to_system_time().unwrap()).unwrap();
    assert_eq!(round.to_unix_secs(), Ok(1_797_379_200));
    #[cfg(windows)]
    assert_eq!(round.nanosecond, 123_456_700);
    #[cfg(not(windows))]
    assert_eq!(round.nanosecond, 123_456_789);

    // Year 0000 round-trips via RFC 3339 and Unix seconds (outside Windows FILETIME range).
    let y0 = parse_rfc3339("0000-01-01T00:00:00Z").unwrap();
    assert_eq!(y0.to_unix_secs(), Ok(-62_167_219_200));
    assert_eq!(y0.format_rfc3339().as_deref(), Ok("0000-01-01T00:00:00Z"));
}

#[test]
fn rfc3339_offsets_case_and_fractional_seconds() {
    let plus = parse_rfc3339("2026-12-16T01:30:00+05:30").unwrap();
    assert_eq!(plus.offset_secs, 5 * 3_600 + 30 * 60);
    assert_eq!(plus.format_rfc3339().as_deref(), Ok("2026-12-16T01:30:00+05:30"));
    let plus_utc = plus.to_utc().unwrap();
    assert_eq!(plus_utc.format_rfc3339().as_deref(), Ok("2026-12-15T20:00:00Z"));
    assert_eq!(plus_utc.to_offset(plus.offset_secs), Ok(plus));

    let minus = parse_rfc3339("2026-12-16T22:15:30.25-05:00").unwrap();
    assert_eq!(minus.offset_secs, -5 * 3_600);
    assert_eq!(minus.nanosecond, 250_000_000);
    assert_eq!(minus.format_rfc3339().as_deref(), Ok("2026-12-16T22:15:30.25-05:00"));
    assert_eq!(
        minus.to_utc().unwrap().format_rfc3339().as_deref(),
        Ok("2026-12-17T03:15:30.25Z"),
    );

    // Maximum-length RFC 3339 (35 bytes) with offset + nanoseconds.
    let max_len = parse_rfc3339("2026-12-16T00:00:00.123456789+09:00").unwrap();
    let mut buf = [0_u8; MAX_RFC3339_LEN];
    let s = format_rfc3339_into(max_len, &mut buf).unwrap();
    assert_eq!(s, "2026-12-16T00:00:00.123456789+09:00");
    assert_eq!(s.len(), MAX_RFC3339_LEN);
    let mut utc_buf = [0_u8; 32];
    assert_eq!(
        max_len.format_rfc3339_utc_into(&mut utc_buf).unwrap(),
        "2026-12-15T15:00:00.123456789Z",
    );

    // Lowercase t/z, -00:00, extreme valid offsets, and sub-nanosecond truncation.
    let lower = parse_rfc3339("2026-12-16t00:00:00.000000001999z").unwrap();
    assert_eq!(lower.nanosecond, 1);
    assert_eq!(lower.offset_secs, 0);
    assert_eq!(lower.format_rfc3339().as_deref(), Ok("2026-12-16T00:00:00.000000001Z"));

    let neg_zero = parse_rfc3339("2026-12-16T00:00:00-00:00").unwrap();
    assert_eq!(neg_zero.offset_secs, 0);
    assert_eq!(neg_zero.format_rfc3339().as_deref(), Ok("2026-12-16T00:00:00Z"));

    let max_off = parse_rfc3339("2026-12-16T00:00:00+23:59").unwrap();
    assert_eq!(max_off.offset_secs, 86_340);
    let min_off = parse_rfc3339("2026-12-16T00:00:00-23:59").unwrap();
    assert_eq!(min_off.offset_secs, -86_340);
    assert_eq!(
        min_off.to_unix_nanos().unwrap() - max_off.to_unix_nanos().unwrap(),
        2 * 86_340_i128 * 1_000_000_000,
    );
}

#[test]
fn rfc3339_and_civil_validation_rejects_invalid_inputs() {
    // Non-leap-year Feb 29 and out-of-range dates.
    assert_eq!(parse_rfc3339("2025-02-29T00:00:00Z"), Err(CivilError::InvalidDate));
    assert_eq!(parse_rfc3339("2100-02-29T00:00:00Z"), Err(CivilError::InvalidDate));
    assert_eq!(parse_rfc3339("1900-02-29T00:00:00Z"), Err(CivilError::InvalidDate));
    assert_eq!(parse_rfc3339("2026-00-10T00:00:00Z"), Err(CivilError::InvalidDate));
    assert_eq!(parse_rfc3339("2026-13-10T00:00:00Z"), Err(CivilError::InvalidDate));
    assert_eq!(parse_rfc3339("2026-04-31T00:00:00Z"), Err(CivilError::InvalidDate));
    assert_eq!(parse_rfc3339("2026-01-00T00:00:00Z"), Err(CivilError::InvalidDate));
    assert_eq!(CivilDateTime::new(2025, 2, 29, 0, 0, 0), Err(CivilError::InvalidDate));

    // Invalid time-of-day.
    assert_eq!(parse_rfc3339("2026-12-16T24:00:00Z"), Err(CivilError::InvalidTime));
    assert_eq!(parse_rfc3339("2026-12-16T00:60:00Z"), Err(CivilError::InvalidTime));
    assert_eq!(parse_rfc3339("2026-12-16T00:00:60Z"), Err(CivilError::InvalidTime));
    assert_eq!(
        CivilDateTime::new(2026, 12, 16, 0, 0, 0)
            .unwrap()
            .with_nanosecond(1_000_000_000),
        Err(CivilError::InvalidTime),
    );

    // Invalid offsets.
    assert_eq!(parse_rfc3339("2026-12-16T00:00:00+24:00"), Err(CivilError::InvalidOffset));
    assert_eq!(parse_rfc3339("2026-12-16T00:00:00-24:00"), Err(CivilError::InvalidOffset));
    assert_eq!(parse_rfc3339("2026-12-16T00:00:00+00:60"), Err(CivilError::InvalidOffset));
    let sub_minute_offset = CivilDateTime::new(2026, 12, 16, 0, 0, 0)
        .unwrap()
        .with_offset_secs(90)
        .unwrap();
    assert_eq!(format_rfc3339(sub_minute_offset), Err(CivilError::InvalidOffset));
    assert_eq!(
        CivilDateTime::new(2026, 12, 16, 0, 0, 0)
            .unwrap()
            .with_offset_secs(86_341),
        Err(CivilError::InvalidOffset),
    );

    // Malformed syntax.
    for bad in [
        "",
        "2026-12-16",
        "2026-12-16T00:00:00",
        "2026-12-16T00:00:00.5",
        "2026-12-16T00:00:00.Z",
        "2026-12-16 00:00:00Z",
        "2026/12/16T00:00:00Z",
        "2026-12-16T00:00:00+0530",
        "2026-12-16T00:00:00+05",
        "2026-12-16T00:00:00Z ",
        "2026-12-16T00:00:00+00:00x",
        "2026-12-16T00:00:00.1aZ",
        "202a-12-16T00:00:00Z",
        "2026-12-16T00:00:00é",
    ] {
        assert_eq!(parse_rfc3339(bad), Err(CivilError::InvalidFormat), "input: {bad:?}");
    }

    // Out-of-range years and epoch bounds.
    let too_late = CivilDateTime::new(10_000, 1, 1, 0, 0, 0).unwrap();
    assert_eq!(format_rfc3339(too_late), Err(CivilError::OutOfRange));
    let neg_year = CivilDateTime::new(-1, 12, 31, 23, 59, 59).unwrap();
    assert_eq!(format_rfc3339(neg_year), Err(CivilError::OutOfRange));
    let mut utc_buf = [0_u8; 32];
    let rollover_hi = parse_rfc3339("9999-12-31T23:59:59-01:00").unwrap();
    assert_eq!(rollover_hi.format_rfc3339_utc_into(&mut utc_buf), Err(CivilError::OutOfRange));
    let rollover_lo = parse_rfc3339("0000-01-01T00:00:00+01:00").unwrap();
    assert_eq!(rollover_lo.format_rfc3339_utc_into(&mut utc_buf), Err(CivilError::OutOfRange));
    assert_eq!(CivilDateTime::from_unix_secs(i64::MAX), Err(CivilError::OutOfRange));
    assert_eq!(CivilDateTime::from_unix_secs(i64::MIN), Err(CivilError::OutOfRange));
    assert_eq!(
        CivilDateTime::from_unix_millis(1_709_249_445_000)
            .unwrap()
            .to_offset(7_200)
            .unwrap()
            .format_rfc3339()
            .as_deref(),
        Ok("2024-03-01T01:30:45+02:00"),
    );
    assert!(CivilDateTime::new(2026, 12, 16, 0, 0, 0).unwrap().is_valid());
    let mut invalid_lit = CivilDateTime::new(2026, 12, 16, 0, 0, 0).unwrap();
    invalid_lit.day = 32;
    assert!(!invalid_lit.is_valid());
    assert_eq!(format_rfc3339(invalid_lit), Err(CivilError::InvalidDate));
}

#[test]
fn rfc3339_seconds_format_millis_truncation_and_buffers() {
    assert_eq!(SecondsFormat::default(), SecondsFormat::Compact);

    // Existing compact default stays unchanged for trailing zeros and whole seconds.
    let trailing = parse_rfc3339("2024-01-02T03:04:05.120Z").unwrap();
    let whole = parse_rfc3339("2024-01-02T03:04:05.000Z").unwrap();
    assert_eq!(trailing.format_rfc3339().as_deref(), Ok("2024-01-02T03:04:05.12Z"));
    assert_eq!(whole.format_rfc3339().as_deref(), Ok("2024-01-02T03:04:05Z"));
    assert_eq!(
        trailing.format_rfc3339_with(SecondsFormat::Compact).as_deref(),
        Ok("2024-01-02T03:04:05.12Z"),
    );
    assert_eq!(
        whole.format_rfc3339_with(SecondsFormat::Compact).as_deref(),
        Ok("2024-01-02T03:04:05Z"),
    );

    // Millis emits exactly 3 fractional digits and truncates sub-millisecond nanoseconds.
    let base = CivilDateTime::new(2024, 1, 2, 3, 4, 5).unwrap();
    let millis_cases = [
        (0_u32, "2024-01-02T03:04:05.000Z"),
        (1, "2024-01-02T03:04:05.000Z"),
        (999_999, "2024-01-02T03:04:05.000Z"),
        (1_000_000, "2024-01-02T03:04:05.001Z"),
        (120_000_000, "2024-01-02T03:04:05.120Z"),
        (999_999_999, "2024-01-02T03:04:05.999Z"),
    ];
    for (ns, expected) in millis_cases {
        let dt = base.with_nanosecond(ns).unwrap();
        assert_eq!(format_rfc3339_with(dt, SecondsFormat::Millis).as_deref(), Ok(expected));
        assert_eq!(dt.format_rfc3339_with(SecondsFormat::Millis).as_deref(), Ok(expected));

        let mut buf = [0_u8; MAX_RFC3339_LEN];
        let s = format_rfc3339_into_with(dt, &mut buf, SecondsFormat::Millis).unwrap();
        assert_eq!(s, expected);
        let mut method_buf = [0_u8; MAX_RFC3339_LEN];
        assert_eq!(dt.format_rfc3339_into_with(&mut method_buf, SecondsFormat::Millis), Ok(expected));

        let mut utc_buf = [0_u8; 32];
        assert_eq!(format_rfc3339_utc_into_with(dt, &mut utc_buf, SecondsFormat::Millis), Ok(expected));

        let reparsed = parse_rfc3339(expected).unwrap();
        assert_eq!(reparsed.nanosecond, (ns / 1_000_000) * 1_000_000);
        assert_eq!(reparsed.to_unix_secs(), dt.to_unix_secs());
    }

    // Truncation across a year/epoch boundary never rounds up.
    let pre_epoch = parse_rfc3339("1969-12-31T23:59:59.999999999Z").unwrap();
    assert_eq!(
        pre_epoch.format_rfc3339_with(SecondsFormat::Millis).as_deref(),
        Ok("1969-12-31T23:59:59.999Z"),
    );
    assert_eq!(
        pre_epoch.format_rfc3339_with(SecondsFormat::Secs).as_deref(),
        Ok("1969-12-31T23:59:59Z"),
    );
    assert_eq!(
        pre_epoch.format_rfc3339_with(SecondsFormat::Micros).as_deref(),
        Ok("1969-12-31T23:59:59.999999Z"),
    );
    assert_eq!(
        pre_epoch.format_rfc3339_with(SecondsFormat::Nanos).as_deref(),
        Ok("1969-12-31T23:59:59.999999999Z"),
    );

    // Explicit positive and negative offsets with both buffer and String formatters.
    let plus = parse_rfc3339("2024-01-02T08:34:05.000+05:30").unwrap();
    assert_eq!(
        plus.format_rfc3339_with(SecondsFormat::Millis).as_deref(),
        Ok("2024-01-02T08:34:05.000+05:30"),
    );
    let mut buf = [0_u8; MAX_RFC3339_LEN];
    assert_eq!(
        plus.format_rfc3339_into_with(&mut buf, SecondsFormat::Millis),
        Ok("2024-01-02T08:34:05.000+05:30"),
    );
    let mut utc_buf = [0_u8; 32];
    assert_eq!(
        plus.format_rfc3339_utc_into_with(&mut utc_buf, SecondsFormat::Millis),
        Ok("2024-01-02T03:04:05.000Z"),
    );

    let minus = parse_rfc3339("2024-01-01T22:04:05.120999-05:00").unwrap();
    assert_eq!(
        minus.format_rfc3339_with(SecondsFormat::Millis).as_deref(),
        Ok("2024-01-01T22:04:05.120-05:00"),
    );
    assert_eq!(
        minus.format_rfc3339_utc_into_with(&mut utc_buf, SecondsFormat::Millis),
        Ok("2024-01-02T03:04:05.120Z"),
    );

    // Other precisions (Micros, Nanos, AutoSi) and zero-padding.
    let zero = CivilDateTime::new(2024, 1, 2, 3, 4, 5).unwrap();
    assert_eq!(zero.format_rfc3339_with(SecondsFormat::Secs).as_deref(), Ok("2024-01-02T03:04:05Z"));
    assert_eq!(zero.format_rfc3339_with(SecondsFormat::Micros).as_deref(), Ok("2024-01-02T03:04:05.000000Z"));
    assert_eq!(zero.format_rfc3339_with(SecondsFormat::Nanos).as_deref(), Ok("2024-01-02T03:04:05.000000000Z"));
    assert_eq!(zero.format_rfc3339_with(SecondsFormat::AutoSi).as_deref(), Ok("2024-01-02T03:04:05Z"));

    let ms_only = zero.with_nanosecond(120_000_000).unwrap();
    assert_eq!(ms_only.format_rfc3339_with(SecondsFormat::AutoSi).as_deref(), Ok("2024-01-02T03:04:05.120Z"));
    let us_only = zero.with_nanosecond(120_450_000).unwrap();
    assert_eq!(us_only.format_rfc3339_with(SecondsFormat::AutoSi).as_deref(), Ok("2024-01-02T03:04:05.120450Z"));
    let ns_only = zero.with_nanosecond(1).unwrap();
    assert_eq!(ns_only.format_rfc3339_with(SecondsFormat::AutoSi).as_deref(), Ok("2024-01-02T03:04:05.000000001Z"));
    assert_eq!(ns_only.format_rfc3339_with(SecondsFormat::Micros).as_deref(), Ok("2024-01-02T03:04:05.000000Z"));
    assert_eq!(ns_only.format_rfc3339_with(SecondsFormat::Nanos).as_deref(), Ok("2024-01-02T03:04:05.000000001Z"));

    // Maximum length with Nanos and explicit offset fits MAX_RFC3339_LEN and MAX_RFC3339_UTC_LEN.
    let with_off = zero.with_offset_secs(9 * 3_600).unwrap();
    let max_str = with_off.format_rfc3339_into_with(&mut buf, SecondsFormat::Nanos).unwrap();
    assert_eq!(max_str, "2024-01-02T03:04:05.000000000+09:00");
    assert_eq!(max_str.len(), MAX_RFC3339_LEN);
    let max_utc = with_off.format_rfc3339_utc_into_with(&mut utc_buf, SecondsFormat::Nanos).unwrap();
    assert_eq!(max_utc, "2024-01-01T18:04:05.000000000Z");
    assert_eq!(max_utc.len(), MAX_RFC3339_UTC_LEN);

    // Validation errors propagate identically for *_with formatters.
    let sub_min = zero.with_offset_secs(90).unwrap();
    assert_eq!(format_rfc3339_with(sub_min, SecondsFormat::Millis), Err(CivilError::InvalidOffset));
    assert_eq!(
        sub_min.format_rfc3339_utc_into_with(&mut utc_buf, SecondsFormat::Millis),
        Ok("2024-01-02T03:02:35.000Z"),
    );
    let too_late = CivilDateTime::new(10_000, 1, 1, 0, 0, 0).unwrap();
    assert_eq!(format_rfc3339_with(too_late, SecondsFormat::Millis), Err(CivilError::OutOfRange));
}
