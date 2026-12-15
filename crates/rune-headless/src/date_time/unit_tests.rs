//! Deterministic unit tests for headless date/time values, proleptic Gregorian calendar geometry,
//! week boundaries, segment editing state machines, and keyboard event mapping.

use rune::{Direction, Key, KeyEvent, Mods};

use super::machine::step_segment;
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

    assert_eq!(midnight.with_hour12(0, false), None);
    assert_eq!(midnight.with_hour12(13, true), None);
    assert_eq!(midnight.with_hour12(12, false), Some(TimeValue::MIDNIGHT));
    assert_eq!(midnight.with_hour12(12, true), Some(TimeValue::NOON));
    assert_eq!(midnight.with_hour12(1, true), TimeValue::hm(13, 0));
    assert_eq!(midnight.with_hour12(11, true), TimeValue::hm(23, 0));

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
    assert!(DateValue::is_leap_year(2000));
    assert!(!DateValue::is_leap_year(1900));
    assert!(!DateValue::is_leap_year(2100));
    assert!(DateValue::is_leap_year(2024));
    assert!(!DateValue::is_leap_year(2025));
    assert!(!DateValue::is_leap_year(2026));

    assert!(DateValue::new(2000, 2, 29).is_some());
    assert!(DateValue::new(2024, 2, 29).is_some());
    assert_eq!(DateValue::new(2100, 2, 29), None);
    assert_eq!(DateValue::new(1900, 2, 29), None);
    assert_eq!(DateValue::new(2025, 2, 29), None);
    assert_eq!(DateValue::new(2026, 4, 31), None);
    assert_eq!(DateValue::new(0, 1, 1), None);
    assert_eq!(DateValue::new(10_000, 1, 1), None);
    assert_eq!(DateValue::days_in_month(2000, 2), 29);
    assert_eq!(DateValue::days_in_month(2100, 2), 28);
    assert_eq!(DateValue::days_in_month(2024, 2), 29);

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
    assert_eq!(
        "2026-04-15 09:05".parse::<DateTimeValue>().unwrap().time(),
        TimeValue::hm(9, 5).unwrap()
    );

    let earlier =
        DateTimeValue::new(DateValue::new(2026, 4, 15).unwrap(), TimeValue::hm(9, 0).unwrap());
    assert!(earlier < dt);
}

#[test]
fn weekday_matches_proleptic_gregorian_calendar() {
    assert_eq!(DateValue::new(1, 1, 1).unwrap().weekday(), Weekday::Monday);
    assert_eq!(DateValue::new(1970, 1, 1).unwrap().weekday(), Weekday::Thursday);
    assert_eq!(DateValue::new(2000, 1, 1).unwrap().weekday(), Weekday::Saturday);
    assert_eq!(DateValue::new(2000, 2, 29).unwrap().weekday(), Weekday::Tuesday);
    assert_eq!(DateValue::new(2024, 2, 29).unwrap().weekday(), Weekday::Thursday);
    assert_eq!(DateValue::new(2026, 4, 3).unwrap().weekday(), Weekday::Friday);
    assert_eq!(DateValue::new(2026, 12, 2).unwrap().weekday(), Weekday::Wednesday);
    assert_eq!(DateValue::new(2100, 2, 28).unwrap().weekday(), Weekday::Sunday);
    assert_eq!(DateValue::new(2100, 3, 1).unwrap().weekday(), Weekday::Monday);
}

#[test]
fn month_and_year_arithmetic_rolls_over_and_clamps_month_end() {
    assert_eq!(DateValue::new(2024, 1, 31).unwrap().add_months(1), DateValue::new(2024, 2, 29));
    assert_eq!(DateValue::new(2025, 1, 31).unwrap().add_months(1), DateValue::new(2025, 2, 28));
    assert_eq!(DateValue::new(2000, 1, 31).unwrap().add_months(1), DateValue::new(2000, 2, 29));
    assert_eq!(DateValue::new(2100, 1, 31).unwrap().add_months(1), DateValue::new(2100, 2, 28));
    assert_eq!(DateValue::new(2026, 12, 31).unwrap().add_months(1), DateValue::new(2027, 1, 31));
    assert_eq!(DateValue::new(2026, 1, 15).unwrap().add_months(-1), DateValue::new(2025, 12, 15));
    assert_eq!(DateValue::new(2026, 3, 31).unwrap().add_months(-13), DateValue::new(2025, 2, 28));

    let feb29 = DateValue::new(2024, 2, 29).unwrap();
    assert_eq!(feb29.add_years(1), DateValue::new(2025, 2, 28));
    assert_eq!(feb29.add_years(4), DateValue::new(2028, 2, 29));
    assert_eq!(feb29.add_years(-4), DateValue::new(2020, 2, 29));
    assert_eq!(DateValue::new(2000, 2, 29).unwrap().add_years(100), DateValue::new(2100, 2, 28));

    assert_eq!(DateValue::new(1, 1, 15).unwrap().add_months(-1), None);
    assert_eq!(DateValue::new(9999, 12, 15).unwrap().add_months(1), None);
    assert_eq!(DateValue::new(1, 5, 1).unwrap().add_years(-1), None);
    assert_eq!(DateValue::new(9999, 5, 1).unwrap().add_years(1), None);
}

#[test]
fn month_grid_aligns_columns_to_first_day_of_week_and_handles_edges() {
    let april = CalendarMonth::new(2026, 4).unwrap();

    let sun = MonthGrid::build(april, Weekday::Sunday);
    assert_eq!(sun.weekdays[0], Weekday::Sunday);
    assert_eq!(sun.weekdays[6], Weekday::Saturday);
    let c0 = sun.weeks[0][0].unwrap();
    assert_eq!(c0.date, DateValue::new(2026, 3, 29).unwrap());
    assert!(!c0.in_month);
    let apr1 = sun.weeks[0][3].unwrap();
    assert_eq!(apr1.date, DateValue::new(2026, 4, 1).unwrap());
    assert!(apr1.in_month);

    let flat: Vec<CalendarDay> = sun.weeks.iter().flatten().map(|c| c.unwrap()).collect();
    assert_eq!(flat.len(), 42);
    for (idx, day) in flat.iter().enumerate() {
        assert_eq!(day.date.weekday(), sun.weekdays[idx % 7]);
        if idx > 0 {
            assert_eq!(flat[idx - 1].date.add_days(1), Some(day.date));
        }
    }

    let mon = MonthGrid::build(april, Weekday::Monday);
    assert_eq!(mon.weekdays[0], Weekday::Monday);
    assert_eq!(mon.weekdays[6], Weekday::Sunday);
    assert_eq!(mon.weeks[0][0].unwrap().date, DateValue::new(2026, 3, 30).unwrap());
    assert_eq!(mon.weeks[0][2].unwrap().date, DateValue::new(2026, 4, 1).unwrap());

    let feb24 = MonthGrid::build(CalendarMonth::new(2024, 2).unwrap(), Weekday::Sunday);
    assert!(feb24.contains(DateValue::new(2024, 2, 29).unwrap()));

    let feb2100 = MonthGrid::build(CalendarMonth::new(2100, 2).unwrap(), Weekday::Monday);
    assert!(feb2100.contains(DateValue::new(2100, 2, 28).unwrap()));
    assert_eq!(feb2100.weeks[0][0].unwrap().date, DateValue::new(2100, 2, 1).unwrap());
    assert_eq!(feb2100.weeks[4][0].unwrap().date, DateValue::new(2100, 3, 1).unwrap());

    let first = MonthGrid::build(CalendarMonth::new(1, 1).unwrap(), Weekday::Sunday);
    assert_eq!(first.weeks[0][0], None);
    assert_eq!(first.weeks[0][1].unwrap().date, DateValue::new(1, 1, 1).unwrap());

    let last = MonthGrid::build(CalendarMonth::new(9999, 12).unwrap(), Weekday::Sunday);
    assert!(last.contains(DateValue::new(9999, 12, 31).unwrap()));
    assert_eq!(last.weeks[5][6], None);
}

#[test]
fn start_and_end_of_week_respect_first_day_of_week() {
    let wed = DateValue::new(2026, 4, 15).unwrap();
    assert_eq!(start_of_week(wed, Weekday::Sunday), DateValue::new(2026, 4, 12).unwrap());
    assert_eq!(end_of_week(wed, Weekday::Sunday), DateValue::new(2026, 4, 18).unwrap());
    assert_eq!(start_of_week(wed, Weekday::Monday), DateValue::new(2026, 4, 13).unwrap());
    assert_eq!(end_of_week(wed, Weekday::Monday), DateValue::new(2026, 4, 19).unwrap());
}

#[test]
fn date_order_from_locale_maps_common_bcp47_tags() {
    assert_eq!(DateOrder::default(), DateOrder::Ymd);
    assert_eq!(DateOrder::Ymd.separator(), "-");
    assert_eq!(DateOrder::Mdy.separator(), "/");
    assert_eq!(DateOrder::Dmy.separator(), "/");
    assert_eq!(DateOrder::from_locale(""), DateOrder::Ymd);
    assert_eq!(DateOrder::from_locale("iso"), DateOrder::Ymd);
    assert_eq!(DateOrder::from_locale("ja-JP"), DateOrder::Ymd);
    assert_eq!(DateOrder::from_locale("zh_CN"), DateOrder::Ymd);
    assert_eq!(DateOrder::from_locale("sv-SE"), DateOrder::Ymd);
    assert_eq!(DateOrder::from_locale("en-US"), DateOrder::Mdy);
    assert_eq!(DateOrder::from_locale("en"), DateOrder::Mdy);
    assert_eq!(DateOrder::from_locale("en-GB"), DateOrder::Dmy);
    assert_eq!(DateOrder::from_locale("de-DE"), DateOrder::Dmy);
    assert_eq!(DateOrder::from_locale("fr"), DateOrder::Dmy);
}

#[test]
fn picker_state_machine_respects_bounds_and_disabling() {
    let min = DateValue::new(2026, 4, 10).unwrap();
    let max = DateValue::new(2026, 4, 20).unwrap();
    let mut st = DatePickerState::new(Some(DateValue::new(2026, 4, 15).unwrap()));

    let eff = st.step(DatePickerEvent::MoveDays(-7), Weekday::Sunday, Some(min), Some(max));
    assert_eq!(st.focused(), min);
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![DatePickerEffect::FocusDate(min)]);

    let eff = st.step(
        DatePickerEvent::MoveMonths { delta: 1, focus_cell: true },
        Weekday::Sunday,
        Some(min),
        Some(max),
    );
    assert_eq!(st.focused(), max);
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![DatePickerEffect::FocusDate(max)]);

    let eff = st.step(
        DatePickerEvent::Select(DateValue::new(2026, 4, 25).unwrap()),
        Weekday::Sunday,
        Some(min),
        Some(max),
    );
    assert!(eff.is_empty());
    assert_eq!(st.selected(), DateValue::new(2026, 4, 15));
}

#[test]
fn segment_phase_state_machine_handles_digits_zero_to_max_and_blur() {
    let mut phase = SegmentEditPhase::Idle;
    let e0 = step_segment_phase(&mut phase, SegmentEditEvent::SegmentFocused(TimeSegment::Hour));
    assert!(e0.is_empty());
    assert_eq!(phase, SegmentEditPhase::Focused { segment: TimeSegment::Hour });

    // Typing '1' in H24 hour (0..=23) stays in Typing since 10 <= 23.
    let e1: Vec<_> = step_segment_phase(
        &mut phase,
        SegmentEditEvent::Digit {
            segment: TimeSegment::Hour,
            digit: 1,
            max_digits: 2,
            min: 0,
            max: 23,
            zero_to_max: false,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(e1, vec![SegmentEditEffect::ApplyDigit { segment: TimeSegment::Hour, value: 1, advance: false }]);
    assert_eq!(phase.typing_for(TimeSegment::Hour), Some((1, 1)));

    // Typing '9' completes '19' and advances.
    let e2: Vec<_> = step_segment_phase(
        &mut phase,
        SegmentEditEvent::Digit {
            segment: TimeSegment::Hour,
            digit: 9,
            max_digits: 2,
            min: 0,
            max: 23,
            zero_to_max: false,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(e2, vec![SegmentEditEffect::ApplyDigit { segment: TimeSegment::Hour, value: 19, advance: true }]);
    assert_eq!(phase, SegmentEditPhase::Focused { segment: TimeSegment::Hour });

    // Typing '0', '0' in H12 hour (1..=12, zero_to_max = true) maps to 12 and advances.
    let e3 = step_segment_phase(
        &mut phase,
        SegmentEditEvent::Digit {
            segment: TimeSegment::Hour,
            digit: 0,
            max_digits: 2,
            min: 1,
            max: 12,
            zero_to_max: true,
        },
    );
    assert!(e3.is_empty());
    let e4: Vec<_> = step_segment_phase(
        &mut phase,
        SegmentEditEvent::Digit {
            segment: TimeSegment::Hour,
            digit: 0,
            max_digits: 2,
            min: 1,
            max: 12,
            zero_to_max: true,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(e4, vec![SegmentEditEffect::ApplyDigit { segment: TimeSegment::Hour, value: 12, advance: true }]);

    // FieldBlurred transitions to Idle and emits CommitField.
    let blur: Vec<_> = step_segment_phase(&mut phase, SegmentEditEvent::FieldBlurred).into_iter().collect();
    assert_eq!(blur, vec![SegmentEditEffect::CommitField]);
    assert!(!phase.is_focused());
}

#[test]
fn step_segment_wraps_clamps_and_aligns_to_multiples() {
    assert_eq!(step_segment(23, 1, 0, 23, 1, true), 0);
    assert_eq!(step_segment(0, -1, 0, 23, 1, true), 23);
    assert_eq!(step_segment(23, 1, 0, 23, 1, false), 23);
    assert_eq!(step_segment(0, -1, 0, 23, 1, false), 0);
    assert_eq!(step_segment(7, 1, 0, 59, 15, true), 15);
    assert_eq!(step_segment(7, -1, 0, 59, 15, true), 0);
    assert_eq!(step_segment(45, 1, 0, 59, 15, true), 0);
    assert_eq!(step_segment(0, -1, 0, 59, 15, true), 45);
}

#[test]
fn picker_key_event_handles_rtl_shift_page_and_modifiers() {
    let d = DateValue::new(2026, 4, 15).unwrap();
    let plain = |key| KeyEvent { key, mods: Mods::default() };
    assert_eq!(picker_key_event(&plain(Key::Left), Direction::Ltr, d), Some(DatePickerEvent::MoveDays(-1)));
    assert_eq!(picker_key_event(&plain(Key::Left), Direction::Rtl, d), Some(DatePickerEvent::MoveDays(1)));
    assert_eq!(picker_key_event(&plain(Key::Right), Direction::Rtl, d), Some(DatePickerEvent::MoveDays(-1)));
    assert_eq!(picker_key_event(&plain(Key::Up), Direction::Ltr, d), Some(DatePickerEvent::MoveDays(-7)));
    assert_eq!(picker_key_event(&plain(Key::Down), Direction::Ltr, d), Some(DatePickerEvent::MoveDays(7)));
    assert_eq!(
        picker_key_event(&plain(Key::PageDown), Direction::Ltr, d),
        Some(DatePickerEvent::MoveMonths { delta: 1, focus_cell: true })
    );
    let shift = Mods { shift: true, ..Mods::default() };
    assert_eq!(
        picker_key_event(&KeyEvent { key: Key::PageUp, mods: shift }, Direction::Ltr, d),
        Some(DatePickerEvent::MoveYears { delta: -1, focus_cell: true })
    );
    assert_eq!(picker_key_event(&plain(Key::Text(" ".into())), Direction::Ltr, d), Some(DatePickerEvent::Select(d)));
    assert_eq!(picker_key_event(&plain(Key::Escape), Direction::Ltr, d), Some(DatePickerEvent::Escape));
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    assert_eq!(picker_key_event(&KeyEvent { key: Key::Left, mods: ctrl }, Direction::Ltr, d), None);
}

#[test]
fn date_labels_default_matches_english_verbatim() {
    let labels = DateLabels::default();

    for m in 1..=12 {
        assert_eq!(labels.month_name(m), DateValue::month_name(m));
        assert_eq!(labels.month_short_name(m), DateValue::month_short_name(m));
    }
    assert_eq!(labels.month_name(0), "");
    assert_eq!(labels.month_name(13), "");
    assert_eq!(labels.month_short_name(0), "");
    assert_eq!(labels.month_short_name(13), "");

    let weekdays = [
        Weekday::Sunday,
        Weekday::Monday,
        Weekday::Tuesday,
        Weekday::Wednesday,
        Weekday::Thursday,
        Weekday::Friday,
        Weekday::Saturday,
    ];
    for wd in weekdays {
        assert_eq!(labels.weekday_short(wd), wd.short_name());
        assert_eq!(labels.weekday_full(wd), wd.full_name());
    }

    let apr2026 = CalendarMonth::new(2026, 4).unwrap();
    assert_eq!(labels.month_title(apr2026), apr2026.title());
    assert_eq!(apr2026.title_with(&labels), "April 2026");

    let d = DateValue::new(2026, 4, 15).unwrap();
    assert_eq!(labels.day_label(d), d.full_label());
    assert_eq!(d.full_label_with(&labels), "Wednesday, April 15, 2026");

    for action in [
        CalendarNavAction::PrevYear,
        CalendarNavAction::PrevMonth,
        CalendarNavAction::NextMonth,
        CalendarNavAction::NextYear,
    ] {
        assert_eq!(labels.nav_label(action), action.label());
    }

    assert_eq!(labels.calendar_label(), "Calendar");
    assert_eq!(labels.grid_label(apr2026), "Calendar, April 2026");
    assert_eq!(labels.choose_date_label(), "Choose date");

    for seg in [DateSegment::Year, DateSegment::Month, DateSegment::Day] {
        assert_eq!(labels.date_segment_label(seg), seg.label());
        assert_eq!(labels.date_time_segment_label(DateTimeSegment::Date(seg)), seg.label());
    }
    for seg in [TimeSegment::Hour, TimeSegment::Minute, TimeSegment::Second, TimeSegment::Period] {
        assert_eq!(labels.time_segment_label(seg), seg.label());
        assert_eq!(labels.date_time_segment_label(DateTimeSegment::Time(seg)), seg.label());
    }

    assert_eq!(labels.am_label(), "AM");
    assert_eq!(labels.pm_label(), "PM");
    assert_eq!(labels.empty_value(), "empty");
    assert_eq!(labels.date_placeholder(DateSegment::Year), "----");
    assert_eq!(labels.date_placeholder(DateSegment::Month), "--");
    assert_eq!(labels.date_placeholder(DateSegment::Day), "--");
    assert_eq!(labels.time_placeholder_text(), "--");
}

#[test]
fn date_labels_japanese_and_custom_formatters() {
    let ja = DateLabels::new()
        .months(["1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月"])
        .weekdays_short(["日", "月", "火", "水", "木", "金", "土"])
        .weekdays_full(["日曜日", "月曜日", "火曜日", "水曜日", "木曜日", "金曜日", "土曜日"])
        .month_title_pattern("{year}年{month}")
        .day_label_pattern("{year}年{month}{day}日 ({weekday})")
        .prev_year("前年")
        .prev_month("前月")
        .next_month("翌月")
        .next_year("翌年")
        .calendar("カレンダー")
        .choose_date("日付を選択")
        .year("年")
        .month("月")
        .day("日")
        .hour("時")
        .minute("分")
        .second("秒")
        .period("午前/午後")
        .am("午前")
        .pm("午後")
        .empty("空");

    let apr2026 = CalendarMonth::new(2026, 4).unwrap();
    let d = DateValue::new(2026, 4, 15).unwrap();
    assert_eq!(ja.month_title(apr2026), "2026年4月");
    assert_eq!(ja.day_label(d), "2026年4月15日 (水曜日)");
    assert_eq!(ja.grid_label(apr2026), "カレンダー, 2026年4月");
    assert_eq!(ja.weekday_short(Weekday::Sunday), "日");
    assert_eq!(ja.weekday_full(Weekday::Wednesday), "水曜日");
    assert_eq!(ja.nav_label(CalendarNavAction::PrevYear), "前年");
    assert_eq!(ja.nav_label(CalendarNavAction::PrevMonth), "前月");
    assert_eq!(ja.nav_label(CalendarNavAction::NextMonth), "翌月");
    assert_eq!(ja.nav_label(CalendarNavAction::NextYear), "翌年");
    assert_eq!(ja.choose_date_label(), "日付を選択");
    assert_eq!(ja.date_segment_label(DateSegment::Year), "年");
    assert_eq!(ja.date_segment_label(DateSegment::Month), "月");
    assert_eq!(ja.date_segment_label(DateSegment::Day), "日");
    assert_eq!(ja.time_segment_label(TimeSegment::Hour), "時");
    assert_eq!(ja.time_segment_label(TimeSegment::Minute), "分");
    assert_eq!(ja.time_segment_label(TimeSegment::Second), "秒");
    assert_eq!(ja.time_segment_label(TimeSegment::Period), "午前/午後");

    let es = DateLabels::new()
        .months([
            "enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto",
            "septiembre", "octubre", "noviembre", "diciembre",
        ])
        .month_title_pattern("{month} de {year}")
        .format_day_label(|date, l| format!("{} de {} de {}", date.day(), l.month_name(date.month()), date.year()))
        .format_grid_label(|m, l| format!("Calendario {}", l.month_title(m)));
    assert_eq!(es.month_title(apr2026), "abril de 2026");
    assert_eq!(es.day_label(d), "15 de abril de 2026");
    assert_eq!(es.grid_label(apr2026), "Calendario abril de 2026");
}

#[test]
fn segment_phase_auto_advanced_swallows_single_separator() {
    let mut phase = SegmentEditPhase::Idle;
    // Separator while Idle is ignored.
    assert!(step_segment_phase(&mut phase, SegmentEditEvent::Separator(DateSegment::Day)).is_empty());
    assert_eq!(phase, SegmentEditPhase::Idle);

    // AutoAdvanced(Month) survives blur of previous segment and async SegmentFocused(Month).
    assert!(step_segment_phase(&mut phase, SegmentEditEvent::AutoAdvanced(DateSegment::Month)).is_empty());
    assert_eq!(phase, SegmentEditPhase::AutoAdvanced { segment: DateSegment::Month });
    assert_eq!(phase.active_segment(), Some(DateSegment::Month));
    assert!(phase.is_focused());

    assert!(step_segment_phase(&mut phase, SegmentEditEvent::SegmentBlurred(DateSegment::Day)).is_empty());
    assert_eq!(phase, SegmentEditPhase::AutoAdvanced { segment: DateSegment::Month });

    assert!(step_segment_phase(&mut phase, SegmentEditEvent::SegmentFocused(DateSegment::Month)).is_empty());
    assert_eq!(phase, SegmentEditPhase::AutoAdvanced { segment: DateSegment::Month });

    // First separator is swallowed once (-> Focused, no AdvanceFocus effect).
    assert!(step_segment_phase(&mut phase, SegmentEditEvent::Separator(DateSegment::Month)).is_empty());
    assert_eq!(phase, SegmentEditPhase::Focused { segment: DateSegment::Month });

    // Second separator from Focused emits AdvanceFocus.
    let eff: Vec<_> = step_segment_phase(&mut phase, SegmentEditEvent::Separator(DateSegment::Month))
        .into_iter()
        .collect();
    assert_eq!(eff, vec![SegmentEditEffect::AdvanceFocus]);
    assert_eq!(phase, SegmentEditPhase::Focused { segment: DateSegment::Month });

    // Typing a partial digit then separator advances and settles the buffer.
    let _ = step_segment_phase(
        &mut phase,
        SegmentEditEvent::Digit {
            segment: DateSegment::Day,
            digit: 2,
            max_digits: 2,
            min: 1,
            max: 31,
            zero_to_max: false,
        },
    );
    assert_eq!(phase.typing_for(DateSegment::Day), Some((2, 1)));
    let eff: Vec<_> = step_segment_phase(&mut phase, SegmentEditEvent::Separator(DateSegment::Day))
        .into_iter()
        .collect();
    assert_eq!(eff, vec![SegmentEditEffect::AdvanceFocus]);
    assert_eq!(phase, SegmentEditPhase::Focused { segment: DateSegment::Day });

    // Settled clears AutoAdvanced into Focused.
    let _ = step_segment_phase(&mut phase, SegmentEditEvent::AutoAdvanced(DateSegment::Year));
    let _ = step_segment_phase(&mut phase, SegmentEditEvent::Settled(DateSegment::Year));
    assert_eq!(phase, SegmentEditPhase::Focused { segment: DateSegment::Year });
}

#[test]
fn date_value_parse_stays_strict_iso_while_parse_with_accepts_relaxed_inputs() {
    assert_eq!(DateValue::parse("2026-3-9"), None);
    assert!("2026-3-9".parse::<DateValue>().is_err());
    assert_eq!(DateValue::parse("2026-03-09"), DateValue::new(2026, 3, 9));

    let de = DateFieldFormat::from_locale("de-DE");
    assert_eq!(DateValue::parse_with("2026-3-9", &de), DateValue::new(2026, 3, 9));
    assert_eq!(DateValue::parse_with("9. 3. 2026", &de), DateValue::new(2026, 3, 9));
    assert_eq!(DateValue::parse_with("09 . 03 . 2026", &de), DateValue::new(2026, 3, 9));
}
