use super::*;

#[test]
fn time_value_validation_and_12h_conversion() {
    assert_eq!(TimeValue::new(24, 0, 0), None);
    assert_eq!(TimeValue::new(0, 60, 0), None);
    assert_eq!(TimeValue::new(0, 0, 60), None);
    assert_eq!(TimeValue::from_seconds(86_400), None);

    let midnight = TimeValue::MIDNIGHT;
    assert_eq!(midnight.hour12(), (12, false));
    assert_eq!(midnight.format_24(false), "00:00");
    assert_eq!(midnight.format_12(false), "12:00 AM");
    assert_eq!(midnight.with_pm(true), TimeValue::NOON);

    let noon = TimeValue::NOON;
    assert_eq!(noon.hour12(), (12, true));
    assert_eq!(noon.format_12(true), "12:00:00 PM");
    assert_eq!(noon.with_pm(false), TimeValue::MIDNIGHT);

    let afternoon = TimeValue::new(14, 5, 9).unwrap();
    assert_eq!(afternoon.hour12(), (2, true));
    assert_eq!(afternoon.format(HourCycle::H24, true), "14:05:09");
    assert_eq!(afternoon.format(HourCycle::H12, true), "02:05:09 PM");
    assert_eq!(afternoon.to_string(), "14:05:09");
    assert_eq!(TimeValue::from_seconds(afternoon.to_seconds()), Some(afternoon));

    // with_hour12 validates 1..=12 and converts AM/PM cleanly.
    assert_eq!(midnight.with_hour12(0, false), None);
    assert_eq!(midnight.with_hour12(13, true), None);
    assert_eq!(midnight.with_hour12(12, false), Some(TimeValue::MIDNIGHT));
    assert_eq!(midnight.with_hour12(12, true), Some(TimeValue::NOON));
    assert_eq!(midnight.with_hour12(1, true), TimeValue::hm(13, 0));
    assert_eq!(midnight.with_hour12(11, true), TimeValue::hm(23, 0));

    // Wrapping seconds.
    assert_eq!(TimeValue::from_seconds_wrapped(-60), TimeValue::hm(23, 59).unwrap());
    assert_eq!(TimeValue::from_seconds_wrapped(86_405), TimeValue::new(0, 0, 5).unwrap());
}

#[test]
fn time_value_parse_and_ordering() {
    assert_eq!("09:30".parse::<TimeValue>(), Ok(TimeValue::hm(9, 30).unwrap()));
    assert_eq!("9:05:45".parse::<TimeValue>(), Ok(TimeValue::new(9, 5, 45).unwrap()));
    assert!("24:00".parse::<TimeValue>().is_err());
    assert!("12:60".parse::<TimeValue>().is_err());
    assert!("12:3".parse::<TimeValue>().is_err());
    assert!("abc".parse::<TimeValue>().is_err());

    assert!(TimeValue::hm(8, 59).unwrap() < TimeValue::hm(9, 0).unwrap());
    assert!(TimeValue::new(9, 0, 0).unwrap() < TimeValue::new(9, 0, 1).unwrap());
}

#[test]
fn date_value_leap_years_clamping_and_arithmetic() {
    assert!(DateValue::is_leap_year(2024));
    assert!(DateValue::is_leap_year(2000));
    assert!(!DateValue::is_leap_year(1900));
    assert!(!DateValue::is_leap_year(2026));

    assert_eq!(DateValue::new(2024, 2, 29).is_some(), true);
    assert_eq!(DateValue::new(2025, 2, 29), None);
    assert_eq!(DateValue::new(2026, 4, 31), None);
    assert_eq!(DateValue::new(0, 1, 1), None);
    assert_eq!(DateValue::new(10_000, 1, 1), None);

    let jan31_leap = DateValue::new(2024, 1, 31).unwrap();
    assert_eq!(jan31_leap.with_month(2), None);
    assert_eq!(jan31_leap.with_month_clamped(2), DateValue::new(2024, 2, 29).unwrap());

    let feb29 = DateValue::new(2024, 2, 29).unwrap();
    assert_eq!(feb29.with_year(2025), None);
    assert_eq!(feb29.with_year_clamped(2025), DateValue::new(2025, 2, 28).unwrap());
    assert_eq!(feb29.add_days(1), DateValue::new(2024, 3, 1));
    assert_eq!(feb29.add_days(-1), DateValue::new(2024, 2, 28));
    assert_eq!(DateValue::new(2025, 12, 31).unwrap().add_days(1), DateValue::new(2026, 1, 1));
    assert_eq!(DateValue::new(2026, 1, 1).unwrap().add_days(-1), DateValue::new(2025, 12, 31));

    let d = DateValue::new(2026, 4, 5).unwrap();
    assert_eq!(d.format(DateOrder::Ymd), "2026-04-05");
    assert_eq!(d.format(DateOrder::Mdy), "04/05/2026");
    assert_eq!(d.format(DateOrder::Dmy), "05/04/2026");
    assert_eq!("2026-04-05".parse::<DateValue>(), Ok(d));
    assert!("2026-02-29".parse::<DateValue>().is_err());
}

#[test]
fn date_time_value_parse_format_and_ordering() {
    let dt = "2026-04-15T14:30:05".parse::<DateTimeValue>().unwrap();
    assert_eq!(dt.date(), DateValue::new(2026, 4, 15).unwrap());
    assert_eq!(dt.time(), TimeValue::new(14, 30, 5).unwrap());
    assert_eq!(dt.to_string(), "2026-04-15T14:30:05");
    assert_eq!(dt.format(DateOrder::Mdy, HourCycle::H12, false), "04/15/2026 02:30 PM");
    assert_eq!("2026-04-15 09:05".parse::<DateTimeValue>().unwrap().time(), TimeValue::hm(9, 5).unwrap());

    let earlier = DateTimeValue::new(DateValue::new(2026, 4, 15).unwrap(), TimeValue::hm(9, 0).unwrap());
    assert!(earlier < dt);
}
