use super::*;
use crate::controls::date_picker::{DatePickerEffect, DatePickerEvent, DatePickerState};
use crate::DateOrder;

#[test]
fn leap_years_and_century_rules() {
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
    assert_eq!(DateValue::days_in_month(2000, 2), 29);
    assert_eq!(DateValue::days_in_month(2100, 2), 28);
    assert_eq!(DateValue::days_in_month(2024, 2), 29);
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

    // Civil bounds 0001-01..=9999-12 return None past edges.
    assert_eq!(DateValue::new(1, 1, 15).unwrap().add_months(-1), None);
    assert_eq!(DateValue::new(9999, 12, 15).unwrap().add_months(1), None);
    assert_eq!(DateValue::new(1, 5, 1).unwrap().add_years(-1), None);
    assert_eq!(DateValue::new(9999, 5, 1).unwrap().add_years(1), None);
}

#[test]
fn month_grid_aligns_columns_to_first_day_of_week_and_handles_edges() {
    // April 2026 starts on Wednesday (2026-04-01) and has 30 days.
    let april = CalendarMonth::new(2026, 4).unwrap();

    // Sunday-first: Wed is column 3 -> 3 leading March days (Mar 29, 30, 31).
    let sun = MonthGrid::build(april, Weekday::Sunday);
    assert_eq!(sun.weekdays[0], Weekday::Sunday);
    assert_eq!(sun.weekdays[6], Weekday::Saturday);
    let c0 = sun.weeks[0][0].unwrap();
    assert_eq!(c0.date, DateValue::new(2026, 3, 29).unwrap());
    assert!(!c0.in_month);
    let apr1 = sun.weeks[0][3].unwrap();
    assert_eq!(apr1.date, DateValue::new(2026, 4, 1).unwrap());
    assert!(apr1.in_month);
    // Every cell is strictly +1 day from the previous cell and matches its column weekday.
    let flat: Vec<CalendarDay> = sun.weeks.iter().flatten().map(|c| c.unwrap()).collect();
    assert_eq!(flat.len(), 42);
    for (idx, day) in flat.iter().enumerate() {
        assert_eq!(day.date.weekday(), sun.weekdays[idx % 7]);
        if idx > 0 {
            assert_eq!(flat[idx - 1].date.add_days(1), Some(day.date));
        }
    }

    // Monday-first: Wed is column 2 -> 2 leading March days (Mar 30, 31).
    let mon = MonthGrid::build(april, Weekday::Monday);
    assert_eq!(mon.weekdays[0], Weekday::Monday);
    assert_eq!(mon.weekdays[6], Weekday::Sunday);
    assert_eq!(mon.weeks[0][0].unwrap().date, DateValue::new(2026, 3, 30).unwrap());
    assert_eq!(mon.weeks[0][2].unwrap().date, DateValue::new(2026, 4, 1).unwrap());

    // February 2024 (leap year) includes Feb 29 and rolls straight to Mar 1.
    let feb24 = MonthGrid::build(CalendarMonth::new(2024, 2).unwrap(), Weekday::Sunday);
    assert!(feb24.contains(DateValue::new(2024, 2, 29).unwrap()));

    // February 2100 (non-leap century) skips Feb 29 and rolls Feb 28 -> Mar 1.
    let feb2100 = MonthGrid::build(CalendarMonth::new(2100, 2).unwrap(), Weekday::Monday);
    assert!(feb2100.contains(DateValue::new(2100, 2, 28).unwrap()));
    assert_eq!(feb2100.weeks[0][0].unwrap().date, DateValue::new(2100, 2, 1).unwrap());
    assert_eq!(feb2100.weeks[4][0].unwrap().date, DateValue::new(2100, 3, 1).unwrap());

    // Civil edge months 0001-01 and 9999-12 leave out-of-range padding cells as None without panicking.
    let first = MonthGrid::build(CalendarMonth::new(1, 1).unwrap(), Weekday::Sunday);
    assert_eq!(first.weeks[0][0], None); // 0001-01-01 is Monday -> Sunday slot is None
    assert_eq!(first.weeks[0][1].unwrap().date, DateValue::new(1, 1, 1).unwrap());

    let last = MonthGrid::build(CalendarMonth::new(9999, 12).unwrap(), Weekday::Sunday);
    assert!(last.contains(DateValue::new(9999, 12, 31).unwrap()));
    assert_eq!(last.weeks[5][6], None);
}

#[test]
fn start_and_end_of_week_respect_first_day_of_week() {
    // 2026-04-15 is Wednesday.
    let wed = DateValue::new(2026, 4, 15).unwrap();
    assert_eq!(start_of_week(wed, Weekday::Sunday), DateValue::new(2026, 4, 12).unwrap());
    assert_eq!(end_of_week(wed, Weekday::Sunday), DateValue::new(2026, 4, 18).unwrap());
    assert_eq!(start_of_week(wed, Weekday::Monday), DateValue::new(2026, 4, 13).unwrap());
    assert_eq!(end_of_week(wed, Weekday::Monday), DateValue::new(2026, 4, 19).unwrap());
}

#[test]
fn date_order_from_locale_maps_common_bcp47_tags() {
    assert_eq!(DateOrder::default(), DateOrder::Ymd);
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

    // Move back 7 days clamps to min (April 10).
    let eff = st.step(DatePickerEvent::MoveDays(-7), Weekday::Sunday, Some(min), Some(max));
    assert_eq!(st.focused(), min);
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![DatePickerEffect::FocusDate(min)]);

    // Move forward 1 month clamps to max (April 20).
    let eff = st.step(DatePickerEvent::MoveMonths { delta: 1, focus_cell: true }, Weekday::Sunday, Some(min), Some(max));
    assert_eq!(st.focused(), max);
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![DatePickerEffect::FocusDate(max)]);

    // Selecting out-of-bounds date emits no effect and keeps previous selection.
    let eff = st.step(DatePickerEvent::Select(DateValue::new(2026, 4, 25).unwrap()), Weekday::Sunday, Some(min), Some(max));
    assert!(eff.is_empty());
    assert_eq!(st.selected(), DateValue::new(2026, 4, 15));
}
