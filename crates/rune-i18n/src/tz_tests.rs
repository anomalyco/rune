use rune_time::CivilDateTime;

use super::tzif::{find_android_entry, parse_posix_tz, parse_tzif};
use super::{
    Disambiguation, IanaTimeZone, LocalMapping, OffsetSpan, SpanCache, TimeZoneError,
    decode_icu_transition, is_valid_iana_id, map_local_with_probe, u_failure,
};
use crate::{DateSkeleton, LocaleFormats, TimeZone};

fn assert_send_sync<T: Send + Sync>() {}

fn build_tzif_v2(default_off: i32, transitions: &[(i64, i32)], footer: &str) -> Vec<u8> {
    let mut offsets = vec![default_off];
    let mut idxs = Vec::with_capacity(transitions.len());
    for &(_, off) in transitions {
        let pos = match offsets.iter().position(|&x| x == off) {
            Some(p) => p,
            None => {
                offsets.push(off);
                offsets.len() - 1
            }
        };
        idxs.push(pos as u8);
    }
    let write_hdr = |out: &mut Vec<u8>, ver: u8, tcnt: usize, tycnt: usize| {
        out.extend_from_slice(b"TZif");
        out.push(ver);
        out.extend_from_slice(&[0u8; 15]);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(tcnt as u32).to_be_bytes());
        out.extend_from_slice(&(tycnt as u32).to_be_bytes());
        out.extend_from_slice(&1u32.to_be_bytes());
    };
    let mut out = Vec::new();
    // Minimal v1 block (0 transitions, 1 ttinfo).
    write_hdr(&mut out, b'2', 0, 1);
    out.extend_from_slice(&default_off.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0]);
    // v2 block (64-bit transitions).
    write_hdr(&mut out, b'2', transitions.len(), offsets.len());
    for &(t, _) in transitions {
        out.extend_from_slice(&t.to_be_bytes());
    }
    out.extend_from_slice(&idxs);
    for &off in &offsets {
        out.extend_from_slice(&off.to_be_bytes());
        out.extend_from_slice(&[0, 0]);
    }
    out.push(0); // NUL abbreviation byte
    out.push(b'\n');
    out.extend_from_slice(footer.as_bytes());
    out.push(b'\n');
    out
}

#[test]
fn utc_fast_path_and_traits() {
    assert_send_sync::<IanaTimeZone>();
    let utc = IanaTimeZone::UTC;
    assert_eq!(utc.as_str(), "UTC");
    assert_eq!(utc.to_string(), "UTC");
    assert_eq!(IanaTimeZone::default(), utc);
    assert_eq!("UTC".parse::<IanaTimeZone>().unwrap(), utc);

    let etc = IanaTimeZone::parse("Etc/UTC").unwrap();
    assert_eq!(etc.as_str(), "Etc/UTC");
    assert_eq!(etc.offset_secs_at(1_768_478_400).unwrap(), 0);
    assert_eq!(etc.to_time_zone_at(0).unwrap(), TimeZone::Utc);

    let dt = utc.to_local(1_768_478_400, 123_456_789).unwrap();
    assert_eq!(
        (
            dt.year,
            dt.month,
            dt.day,
            dt.hour,
            dt.minute,
            dt.second,
            dt.offset_secs
        ),
        (2026, 1, 15, 12, 0, 0, 0)
    );
    assert_eq!(dt.nanosecond, 123_456_789);
    assert_eq!(utc.to_utc(dt).unwrap(), dt);
    assert_eq!(
        utc.to_epoch_ms(dt, Disambiguation::Reject).unwrap(),
        1_768_478_400_123
    );

    // Invalid wall-clock date is rejected.
    let bad = CivilDateTime {
        year: 2026,
        month: 2,
        day: 30,
        hour: 0,
        minute: 0,
        second: 0,
        nanosecond: 0,
        offset_secs: 0,
    };
    assert!(matches!(
        utc.map_local(bad),
        Err(TimeZoneError::InvalidDateTime(_))
    ));
}

#[test]
fn rejects_invalid_iana_names() {
    for bad in [
        "",
        "../UTC",
        "/UTC",
        "UTC/",
        "America//New_York",
        "America\\New_York",
        "America/./New_York",
        "+05:30",
        "-04:00",
        "GMT+05:00",
        "America/New York",
    ] {
        assert!(!is_valid_iana_id(bad), "syntax should reject {bad:?}");
        assert_eq!(
            IanaTimeZone::parse(bad),
            Err(TimeZoneError::InvalidName),
            "parse should reject {bad:?}"
        );
    }
    assert!(!is_valid_iana_id(&"A".repeat(256)));
}

#[test]
fn os_zones_and_dst_transitions() {
    // Skip only in bare containers without host tzdata.
    let ny = match IanaTimeZone::parse("America/New_York") {
        Ok(tz) => tz,
        Err(TimeZoneError::Unavailable) => return,
        Err(err) => panic!("unexpected error loading America/New_York: {err}"),
    };
    assert_eq!(
        IanaTimeZone::parse("Mars/Olympus"),
        Err(TimeZoneError::InvalidName)
    );
    assert_eq!(ny.offset_secs_at(1_768_478_400).unwrap(), -18_000); // Jan EST
    assert_eq!(ny.offset_secs_at(1_784_116_800).unwrap(), -14_400); // Jul EDT
    let ny_jan = ny.to_local_ms(1_768_478_400_000).unwrap();
    assert_eq!(
        (
            ny_jan.year,
            ny_jan.month,
            ny_jan.day,
            ny_jan.hour,
            ny_jan.offset_secs
        ),
        (2026, 1, 15, 7, -18_000)
    );
    let lt = ny.to_local_time(1_768_478_400_000).unwrap();
    assert_eq!((lt.hour, lt.offset), (7, -18_000));
    assert_eq!(
        ny.to_time_zone_at(1_768_478_400_000).unwrap(),
        TimeZone::FixedOffset(-18_000)
    );
    assert_eq!(
        LocaleFormats::new("en-US").time(
            1_768_478_400_000,
            DateSkeleton::Hm,
            ny.to_time_zone_at(1_768_478_400_000).unwrap()
        ),
        "07:00"
    );

    // America/New_York 2026-03-08 spring-forward gap: 01:59:59-05:00 -> 03:00:00-04:00 (07:00Z).
    let gap_mid = CivilDateTime::new(2026, 3, 8, 2, 30, 0).unwrap();
    match ny.map_local(gap_mid).unwrap() {
        LocalMapping::Gap {
            earlier,
            later,
            before_offset_secs,
            after_offset_secs,
        } => {
            assert_eq!((before_offset_secs, after_offset_secs), (-18_000, -14_400));
            assert_eq!(earlier.to_unix_secs().unwrap(), 1_772_951_400); // 06:30Z (01:30-05:00)
            assert_eq!(
                (earlier.hour, earlier.minute, earlier.offset_secs),
                (1, 30, -18_000)
            );
            assert_eq!(later.to_unix_secs().unwrap(), 1_772_955_000); // 07:30Z (03:30-04:00)
            assert_eq!(
                (later.hour, later.minute, later.offset_secs),
                (3, 30, -14_400)
            );
        }
        other => panic!("expected Gap, got {other:?}"),
    }
    assert_eq!(
        ny.to_utc(gap_mid).unwrap().to_unix_secs().unwrap(),
        1_772_955_000
    );
    assert_eq!(
        ny.to_utc_with(gap_mid, Disambiguation::Earlier)
            .unwrap()
            .to_unix_secs()
            .unwrap(),
        1_772_951_400
    );
    assert_eq!(
        ny.to_utc_with(gap_mid, Disambiguation::Later)
            .unwrap()
            .to_unix_secs()
            .unwrap(),
        1_772_955_000
    );
    assert_eq!(
        ny.to_utc_with(gap_mid, Disambiguation::Reject),
        Err(TimeZoneError::NonExistent)
    );
    // Exact gap edges: 02:00:00 is inside the gap, 03:00:00 is the first valid EDT instant.
    assert_eq!(
        ny.to_utc(CivilDateTime::new(2026, 3, 8, 2, 0, 0).unwrap())
            .unwrap()
            .to_unix_secs()
            .unwrap(),
        1_772_953_200
    );
    assert!(
        matches!(ny.map_local(CivilDateTime::new(2026, 3, 8, 3, 0, 0).unwrap()).unwrap(), LocalMapping::Single(d) if d.to_unix_secs().unwrap() == 1_772_953_200)
    );

    // America/New_York 2026-11-01 fall-back fold: 01:00..02:00 occurs at -04:00 (05:00Z) and -05:00 (06:00Z).
    let fold_mid = CivilDateTime::new(2026, 11, 1, 1, 30, 0).unwrap();
    match ny.map_local(fold_mid).unwrap() {
        LocalMapping::Ambiguous { earlier, later } => {
            assert_eq!(
                (earlier.to_unix_secs().unwrap(), earlier.offset_secs),
                (1_793_511_000, -14_400)
            );
            assert_eq!(
                (later.to_unix_secs().unwrap(), later.offset_secs),
                (1_793_514_600, -18_000)
            );
        }
        other => panic!("expected Ambiguous, got {other:?}"),
    }
    assert_eq!(
        ny.to_utc(fold_mid).unwrap().to_unix_secs().unwrap(),
        1_793_511_000
    );
    assert_eq!(
        ny.to_utc_with(fold_mid, Disambiguation::Earlier)
            .unwrap()
            .to_unix_secs()
            .unwrap(),
        1_793_511_000
    );
    assert_eq!(
        ny.to_utc_with(fold_mid, Disambiguation::Later)
            .unwrap()
            .to_unix_secs()
            .unwrap(),
        1_793_514_600
    );
    assert_eq!(
        ny.to_utc_with(fold_mid, Disambiguation::Reject),
        Err(TimeZoneError::Ambiguous)
    );
    // Exact fold edges: 01:00:00 is ambiguous, 02:00:00 is unique EST (07:00Z).
    assert!(matches!(
        ny.map_local(CivilDateTime::new(2026, 11, 1, 1, 0, 0).unwrap())
            .unwrap(),
        LocalMapping::Ambiguous { .. }
    ));
    assert!(
        matches!(ny.map_local(CivilDateTime::new(2026, 11, 1, 2, 0, 0).unwrap()).unwrap(), LocalMapping::Single(d) if d.to_unix_secs().unwrap() == 1_793_516_400)
    );

    // Europe/Lisbon, Australia/Sydney (southern hemisphere), Asia/Kolkata (+05:30), Pacific/Chatham (+12:45/+13:45).
    let lisbon = IanaTimeZone::parse("Europe/Lisbon").unwrap();
    assert_eq!(lisbon.offset_secs_at(1_768_478_400).unwrap(), 0);
    assert_eq!(lisbon.offset_secs_at(1_784_116_800).unwrap(), 3_600);

    let sydney = IanaTimeZone::parse("Australia/Sydney").unwrap();
    assert_eq!(sydney.offset_secs_at(1_768_478_400).unwrap(), 39_600); // Jan AEDT
    assert_eq!(sydney.offset_secs_at(1_784_116_800).unwrap(), 36_000); // Jul AEST
    assert_eq!(
        sydney
            .to_utc_with(
                CivilDateTime::new(2026, 4, 5, 2, 30, 0).unwrap(),
                Disambiguation::Earlier
            )
            .unwrap()
            .to_unix_secs()
            .unwrap(),
        1_775_316_600
    );
    assert_eq!(
        sydney
            .to_utc_with(
                CivilDateTime::new(2026, 4, 5, 2, 30, 0).unwrap(),
                Disambiguation::Later
            )
            .unwrap()
            .to_unix_secs()
            .unwrap(),
        1_775_320_200
    );
    assert_eq!(
        sydney
            .to_utc(CivilDateTime::new(2026, 10, 4, 2, 30, 0).unwrap())
            .unwrap()
            .to_unix_secs()
            .unwrap(),
        1_791_045_000
    );

    let kolkata = IanaTimeZone::parse("Asia/Kolkata").unwrap();
    assert_eq!(kolkata.offset_secs_at(1_768_478_400).unwrap(), 19_800);
    assert_eq!(kolkata.offset_secs_at(1_784_116_800).unwrap(), 19_800);

    let chatham = IanaTimeZone::parse("Pacific/Chatham").unwrap();
    assert_eq!(chatham.offset_secs_at(1_768_478_400).unwrap(), 49_500); // Jan +13:45
    assert_eq!(chatham.offset_secs_at(1_784_116_800).unwrap(), 45_900); // Jul +12:45
}

#[test]
fn tzif_parser_posix_footer_and_android_index() {
    let raw = build_tzif_v2(-17_762, &[(0, -18_000)], "EST5EDT,M3.2.0,M11.1.0");
    let data = parse_tzif(&raw).unwrap();
    assert_eq!(data.span_at(-1).unwrap().offset_secs, -17_762);
    assert_eq!(data.span_at(1_772_953_199).unwrap().offset_secs, -18_000);
    assert_eq!(data.span_at(1_772_953_200).unwrap().offset_secs, -14_400);
    assert_eq!(data.span_at(1_793_512_800).unwrap().offset_secs, -18_000);

    // Chatham POSIX footer with angle-bracket abbr and sub-hour transition times.
    let ch = parse_posix_tz("<+1245>-12:45<+1345>,M9.5.0/2:45,M4.1.0/3:45").unwrap();
    assert_eq!(ch.span_at(1_775_311_199).unwrap().offset_secs, 49_500);
    assert_eq!(ch.span_at(1_775_311_200).unwrap().offset_secs, 45_900);
    assert_eq!(ch.span_at(1_790_431_200).unwrap().offset_secs, 49_500);

    // Julian J60 always lands on March 1 regardless of leap year.
    let jul = parse_posix_tz("UTC0DST,J60/0,J300/0").unwrap();
    assert_eq!(jul.span_at(1_709_251_199).unwrap().offset_secs, 0); // 2024 leap
    assert_eq!(jul.span_at(1_709_251_200).unwrap().offset_secs, 3_600);
    assert_eq!(jul.span_at(1_740_787_199).unwrap().offset_secs, 0); // 2025 non-leap
    assert_eq!(jul.span_at(1_740_787_200).unwrap().offset_secs, 3_600);

    // Fixed offset without DST.
    let ist = parse_posix_tz("IST-5:30").unwrap();
    assert_eq!(ist.span_at(0).unwrap().offset_secs, 19_800);

    // Malformed TZif and POSIX strings fail closed.
    assert_eq!(parse_tzif(b"nope").err(), Some(TimeZoneError::InvalidName));
    assert_eq!(
        parse_tzif(&raw[..30]).err(),
        Some(TimeZoneError::InvalidName)
    );
    assert!(parse_posix_tz("BAD").is_none());
    assert!(parse_posix_tz("EST5EDT,M13.1.0,M11.1.0").is_none());

    // Android tzdata 52-byte index entry parsing.
    let mut index = vec![0u8; 104];
    index[..7].copy_from_slice(b"Etc/UTC");
    index[40..44].copy_from_slice(&128u32.to_be_bytes());
    index[44..48].copy_from_slice(&56u32.to_be_bytes());
    assert_eq!(find_android_entry(&index, "Etc/UTC"), Some((128, 56)));
    assert_eq!(find_android_entry(&index, "Missing/Zone"), None);
    assert_eq!(find_android_entry(&index[..50], "Etc/UTC"), None);

    #[cfg(unix)]
    {
        let tz = IanaTimeZone::from_tzif_for_test("Test/NY", data);
        assert_eq!(tz.offset_secs_at(1_772_953_200).unwrap(), -14_400);
    }
}

#[test]
fn span_cache_merges_and_bounds_and_24h_gap() {
    let mut cache = SpanCache::default();
    cache.insert(OffsetSpan {
        start: Some(0),
        end: Some(86_400),
        offset_secs: -18_000,
    });
    cache.insert(OffsetSpan {
        start: Some(86_400),
        end: Some(172_800),
        offset_secs: -18_000,
    });
    assert_eq!(cache.len(), 1);
    assert_eq!(
        cache.get(100_000).unwrap(),
        OffsetSpan {
            start: Some(0),
            end: Some(172_800),
            offset_secs: -18_000
        }
    );
    cache.insert(OffsetSpan {
        start: Some(172_800),
        end: Some(259_200),
        offset_secs: -14_400,
    });
    assert_eq!(cache.len(), 2);
    for i in 0..100_i64 {
        cache.insert(OffsetSpan {
            start: Some(i * 10),
            end: Some(i * 10 + 10),
            offset_secs: (i % 2) as i32 * 3_600,
        });
    }
    assert!(cache.len() <= 64);

    // 24-hour date-line jump (-10:00 -> +14:00 at t = 1_000_000).
    let t = 1_000_000_i64;
    let probe = |x: i64| {
        Ok(if x < t {
            OffsetSpan {
                start: None,
                end: Some(t),
                offset_secs: -36_000,
            }
        } else {
            OffsetSpan {
                start: Some(t),
                end: None,
                offset_secs: 50_400,
            }
        })
    };
    let mid_gap = t; // strictly between t - 36_000 and t + 50_400
    assert!(matches!(
        map_local_with_probe(mid_gap, 0, mid_gap - 90_000, mid_gap + 90_000, probe).unwrap(),
        LocalMapping::Gap {
            before_offset_secs: -36_000,
            after_offset_secs: 50_400,
            ..
        }
    ));
}

#[test]
fn tzif_rejects_leap_seconds_and_duplicate_transitions() {
    let write_hdr = |out: &mut Vec<u8>, ver: u8, leapcnt: u32, tcnt: u32, tycnt: u32| {
        out.extend_from_slice(b"TZif");
        out.push(ver);
        out.extend_from_slice(&[0u8; 15]);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&leapcnt.to_be_bytes());
        out.extend_from_slice(&tcnt.to_be_bytes());
        out.extend_from_slice(&tycnt.to_be_bytes());
        out.extend_from_slice(&1u32.to_be_bytes());
    };

    // Valid-sized TZif v1 payload with leapcnt = 1 (4-byte occur + 4-byte corr).
    let mut v1_leap = Vec::new();
    write_hdr(&mut v1_leap, 0, 1, 0, 1);
    v1_leap.extend_from_slice(&0i32.to_be_bytes());
    v1_leap.extend_from_slice(&[0, 0, 0]);
    v1_leap.extend_from_slice(&78_796_800i32.to_be_bytes());
    v1_leap.extend_from_slice(&1i32.to_be_bytes());
    assert_eq!(parse_tzif(&v1_leap).err(), Some(TimeZoneError::Unavailable));

    // Valid-sized TZif v2 payload with h2.leap = 1 (8-byte occur + 4-byte corr).
    let mut v2_leap = Vec::new();
    write_hdr(&mut v2_leap, b'2', 0, 0, 1);
    v2_leap.extend_from_slice(&0i32.to_be_bytes());
    v2_leap.extend_from_slice(&[0, 0, 0]);
    write_hdr(&mut v2_leap, b'2', 1, 0, 1);
    v2_leap.extend_from_slice(&0i32.to_be_bytes());
    v2_leap.extend_from_slice(&[0, 0, 0]);
    v2_leap.extend_from_slice(&78_796_800i64.to_be_bytes());
    v2_leap.extend_from_slice(&1i32.to_be_bytes());
    v2_leap.extend_from_slice(b"\nUTC0\n");
    assert_eq!(parse_tzif(&v2_leap).err(), Some(TimeZoneError::Unavailable));

    // Duplicate and decreasing transition timestamps are rejected; strictly ascending succeeds.
    let dup = build_tzif_v2(0, &[(1_000, 3_600), (1_000, 7_200)], "UTC0");
    assert_eq!(parse_tzif(&dup).err(), Some(TimeZoneError::InvalidName));
    let dec = build_tzif_v2(0, &[(2_000, 3_600), (1_000, 7_200)], "UTC0");
    assert_eq!(parse_tzif(&dec).err(), Some(TimeZoneError::InvalidName));
    let asc = build_tzif_v2(0, &[(1_000, 3_600), (1_001, 7_200)], "UTC0");
    assert!(parse_tzif(&asc).is_ok());
}

#[test]
fn windows_icu_transition_query_propagates_errors_instead_of_none() {
    assert!(!u_failure(0));
    assert!(!u_failure(-128));
    assert!(u_failure(1));

    // ICU failure (status > 0) must return Err, never Ok(None) (which would cache unbounded spans).
    assert_eq!(
        decode_icu_transition(0, 1, 0.0),
        Err(TimeZoneError::Unavailable)
    );
    assert_eq!(
        decode_icu_transition(1, 1, 1_000.0),
        Err(TimeZoneError::Unavailable)
    );

    // Only status <= 0 with found == 0 represents an absent transition.
    assert_eq!(decode_icu_transition(0, 0, 0.0), Ok(None));
    assert_eq!(decode_icu_transition(0, -128, 0.0), Ok(None));

    // Valid transitions (including negative ICU warning codes and sub-second negative ms).
    assert_eq!(
        decode_icu_transition(1, 0, 1_772_953_200_000.0),
        Ok(Some(1_772_953_200))
    );
    assert_eq!(decode_icu_transition(1, -128, -1.0), Ok(Some(-1)));

    // Non-finite or out-of-range reported transitions must not be coerced to Ok(None).
    assert_eq!(
        decode_icu_transition(1, 0, f64::NAN),
        Err(TimeZoneError::OutOfRange)
    );
    assert_eq!(
        decode_icu_transition(1, 0, f64::INFINITY),
        Err(TimeZoneError::OutOfRange)
    );
    assert_eq!(
        decode_icu_transition(1, 0, 9.0e15),
        Err(TimeZoneError::OutOfRange)
    );
}
