use std::borrow::Cow;
use std::sync::Arc;

use rune::locale::{DateLocaleData, DateLocaleSource};

use super::{CalendarMonth, CalendarNavAction, DateLabels, DateSegment, DateValue, Weekday};

struct FrenchSource;

impl DateLocaleSource for FrenchSource {
    fn date_locale_data(&self) -> DateLocaleData {
        DateLocaleData {
            months: [
                "janvier", "février", "mars", "avril", "mai", "juin",
                "juillet", "août", "septembre", "octobre", "novembre", "décembre",
            ]
            .map(Cow::Borrowed),
            months_short: [
                "janv.", "févr.", "mars", "avr.", "mai", "juin",
                "juil.", "août", "sept.", "oct.", "nov.", "déc.",
            ]
            .map(Cow::Borrowed),
            months_format: None,
            weekdays_short: ["di", "lu", "ma", "me", "je", "ve", "sa"].map(Cow::Borrowed),
            weekdays_full: [
                "dimanche", "lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi",
            ]
            .map(Cow::Borrowed),
            am: Cow::Borrowed("AM"),
            pm: Cow::Borrowed("PM"),
            month_title_pattern: Cow::Borrowed("{month} {year}"),
            day_label_pattern: Cow::Borrowed("{weekday} {day} {month} {year}"),
            format_month_title: None,
            format_day_label: None,
        }
    }
}

struct PolishSource;

impl DateLocaleSource for PolishSource {
    fn date_locale_data(&self) -> DateLocaleData {
        DateLocaleData {
            months: [
                "styczeń", "luty", "marzec", "kwiecień", "maj", "czerwiec",
                "lipiec", "sierpień", "wrzesień", "październik", "listopad", "grudzień",
            ]
            .map(Cow::Borrowed),
            months_short: [
                "sty", "lut", "mar", "kwi", "maj", "cze",
                "lip", "sie", "wrz", "paź", "lis", "gru",
            ]
            .map(Cow::Borrowed),
            months_format: Some(
                [
                    "stycznia", "lutego", "marca", "kwietnia", "maja", "czerwca",
                    "lipca", "sierpnia", "września", "października", "listopada", "grudnia",
                ]
                .map(Cow::Borrowed),
            ),
            weekdays_short: ["ndz", "pon", "wt", "śr", "czw", "pt", "sob"].map(Cow::Borrowed),
            weekdays_full: [
                "niedziela", "poniedziałek", "wtorek", "środa", "czwartek", "piątek", "sobota",
            ]
            .map(Cow::Borrowed),
            am: Cow::Borrowed("AM"),
            pm: Cow::Borrowed("PM"),
            month_title_pattern: Cow::Borrowed("{month} {year}"),
            day_label_pattern: Cow::Borrowed("{weekday}, {day} {month} {year}"),
            format_month_title: None,
            format_day_label: None,
        }
    }
}

#[test]
fn from_locale_populates_names_patterns_and_preserves_ui_chrome_defaults() {
    let fr = DateLabels::from_locale(&FrenchSource).prev_month("Mois précédent");
    assert_eq!(fr.month_name(1), "janvier");
    assert_eq!(fr.month_short_name(2), "févr.");
    assert_eq!(fr.weekday_short(Weekday::Monday), "lu");
    assert_eq!(fr.weekday_full(Weekday::Wednesday), "mercredi");
    assert_eq!(fr.month_title(CalendarMonth::new(2026, 4).unwrap()), "avril 2026");
    assert_eq!(fr.day_label(DateValue::new(2026, 4, 15).unwrap()), "mercredi 15 avril 2026");

    // Chained UI chrome overrides apply while unset chrome keeps English defaults.
    assert_eq!(fr.nav_label(CalendarNavAction::PrevMonth), "Mois précédent");
    assert_eq!(fr.nav_label(CalendarNavAction::NextMonth), "Next month");
    assert_eq!(fr.choose_date_label(), "Choose date");
    assert_eq!(fr.date_segment_label(DateSegment::Year), "Year");
}

#[test]
fn from_locale_distinguishes_standalone_and_genitive_months_and_supports_dyn_source() {
    let dyn_source: &dyn DateLocaleSource = &PolishSource;
    let pl = DateLabels::from_locale(dyn_source);

    // Calendar headings and standalone month lookups keep nominative forms.
    assert_eq!(pl.month_name(1), "styczeń");
    assert_eq!(pl.month_name(4), "kwiecień");
    assert_eq!(pl.month_title(CalendarMonth::new(2026, 4).unwrap()), "kwiecień 2026");

    // Full accessible day labels use the inflected genitive form.
    assert_eq!(
        pl.day_label(DateValue::new(2026, 4, 15).unwrap()),
        "środa, 15 kwietnia 2026"
    );
}

#[test]
fn from_locale_uses_direct_formatters_when_supplied() {
    let data = DateLocaleData {
        months: ["1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月"]
            .map(Cow::Borrowed),
        months_short: ["1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月"]
            .map(Cow::Borrowed),
        months_format: None,
        weekdays_short: ["日", "月", "火", "水", "木", "金", "土"].map(Cow::Borrowed),
        weekdays_full: ["日曜日", "月曜日", "火曜日", "水曜日", "木曜日", "金曜日", "土曜日"]
            .map(Cow::Borrowed),
        am: Cow::Borrowed("午前"),
        pm: Cow::Borrowed("午後"),
        month_title_pattern: Cow::Borrowed(""),
        day_label_pattern: Cow::Borrowed(""),
        format_month_title: Some(Arc::new(|y, m| format!("{y}年{m}月"))),
        format_day_label: Some(Arc::new(|y, m, d| format!("{y}年{m}月{d}日"))),
    };
    let ja = DateLabels::from_locale(&data);
    assert_eq!(ja.am_label(), "午前");
    assert_eq!(ja.pm_label(), "午後");
    assert_eq!(ja.month_title(CalendarMonth::new(2026, 1).unwrap()), "2026年1月");
    assert_eq!(ja.day_label(DateValue::new(2026, 4, 15).unwrap()), "2026年4月15日");
}