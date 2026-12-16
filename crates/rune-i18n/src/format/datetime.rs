//! Locale-aware date, time, relative time, and calendar-name formatting types and native backend.

#![forbid(unsafe_code)]

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::borrow::Cow;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use rune_core::{DateFieldFormat, DateLocaleData, HourCycle, LocalTime, NameWidth};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use super::PluralCategory;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use super::names_data::{self, DateLayout};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use super::relative_data;

/// CLDR date and time formatting skeleton.
#[allow(clippy::upper_case_acronyms)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DateSkeleton {
    /// Short numeric date (`yMd`, e.g. `3/3/2026`, `03.03.2026`, `2026/03/03`).
    YMd,
    /// Abbreviated month, day, and year (`yMMMd`, e.g. `Mar 3, 2026`, `3. März 2026`, `2026年3月3日`).
    YMMMd,
    /// Full month, day, and year (`yMMMMd`, e.g. `March 3, 2026`, `3. März 2026`, `2026年3月3日`).
    YMMMMd,
    /// Abbreviated weekday, abbreviated month, and day (`MMMEd`, e.g. `Tue, Mar 3`).
    MMMEd,
    /// Full weekday, full month, day, and year (`yMMMMEEEEd`, e.g. `Tuesday, March 3, 2026`).
    YMMMMEEEEd,
    /// Standalone full month and year (`yMMMM`, e.g. `March 2026`, `2026年3月`, `marzec 2026`).
    YMMMM,
    /// Abbreviated month and day (`MMMd`, e.g. `Mar 3`, `3. März`).
    MMMd,
    /// Full weekday name (`EEEE`, e.g. `Tuesday`, `Dienstag`, `火曜日`).
    EEEE,
    /// Locale-preferred hour and minute (`jm`, e.g. `2:05 PM` or `14:05`).
    Jm,
    /// Locale-preferred hour, minute, and second (`jms`, e.g. `2:05:09 PM` or `14:05:09`).
    Jms,
    /// 24-hour clock hour and minute (`Hm`, e.g. `14:05`).
    Hm,
    /// 24-hour clock hour, minute, and second (`Hms`, e.g. `14:05:09`).
    Hms,
    /// Abbreviated weekday, month, day, and locale time (`MMMEdjm`, e.g. `Tue, Mar 3, 2:05 PM`).
    MMMEdJm,
    /// Abbreviated date and locale time (`yMMMdjm`, e.g. `Mar 3, 2026, 2:05 PM`).
    YMMMdJm,
    /// Short numeric date and locale time (`yMdjm`, e.g. `3/3/2026, 2:05 PM`).
    YMdJm,
}

/// Time zone used when formatting an epoch-millisecond timestamp.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TimeZone {
    /// Host operating system or browser's local time zone (including historical DST rules).
    #[default]
    Local,
    /// Coordinated Universal Time (`UTC+00:00`).
    Utc,
    /// Fixed offset east of UTC in seconds (e.g. `+3600` for `UTC+01:00`, `-18000` for `UTC-05:00`).
    FixedOffset(i32),
}

/// Time unit for locale-aware relative time formatting (`relative`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RelativeUnit {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

impl RelativeUnit {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(super) const fn index(self) -> usize {
        self as usize
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) const fn intl_name(self) -> &'static str {
        match self {
            Self::Second => "second",
            Self::Minute => "minute",
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Quarter => "quarter",
            Self::Year => "year",
        }
    }
}

/// Controls whether named relative words such as `"yesterday"` or `"昨日"` are used (`Auto`) or
/// numeric wording such as `"1 day ago"` is always used (`Always`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RelativeNumeric {
    /// Prefer idiomatic words when the locale defines one (e.g. `"yesterday"`, `"昨日"`).
    #[default]
    Auto,
    /// Always use numeric phrasing (e.g. `"1 day ago"`, `"1 日前"`).
    Always,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn format_date_time(
    tag: &str,
    hour_cycle: HourCycle,
    epoch_ms: i64,
    skeleton: DateSkeleton,
    tz: TimeZone,
) -> String {
    let lt = match tz {
        TimeZone::Local => LocalTime::at(epoch_ms),
        TimeZone::Utc => LocalTime::at_offset(epoch_ms, 0),
        TimeZone::FixedOffset(secs) => LocalTime::at_offset(epoch_ms, secs),
    };
    let secs = epoch_ms.div_euclid(1000).saturating_add(i64::from(lt.offset));
    let days = secs.div_euclid(86_400);
    // 1970-01-01 was a Thursday (4 where Sunday = 0).
    let dow = ((days.rem_euclid(7) + 4) % 7) as usize;
    let month_idx = (lt.month.saturating_sub(1) as usize).min(11);

    let (names, layout) = names_data::lookup(tag);
    let m_standalone = names_data::split_12(names.months_wide)[month_idx];
    let m_format = names
        .months_format
        .map_or(m_standalone, |f| names_data::split_12(f)[month_idx]);
    let m_abbr = names_data::split_12(names.months_abbr)[month_idx];
    let wd_wide = names_data::split_7(names.weekdays_wide)[dow];
    let wd_abbr = names_data::split_7(names.weekdays_abbr)[dow];

    let fmt_time = |with_seconds: bool, force_24: bool| -> String {
        if force_24 || hour_cycle.is_24_hour() {
            if with_seconds {
                format!("{:02}:{:02}:{:02}", lt.hour, lt.minute, lt.second)
            } else {
                format!("{:02}:{:02}", lt.hour, lt.minute)
            }
        } else {
            let h12 = match lt.hour % 12 {
                0 => 12,
                h => h,
            };
            let period = if lt.hour < 12 { names.am } else { names.pm };
            let clock = if with_seconds {
                format!("{h12}:{:02}:{:02}", lt.minute, lt.second)
            } else {
                format!("{h12}:{:02}", lt.minute)
            };
            if names.period_before_time {
                format!("{period} {clock}")
            } else {
                format!("{clock} {period}")
            }
        }
    };

    let y = lt.year;
    let d = lt.day;
    let date_part = |sk: DateSkeleton| -> String {
        match sk {
            DateSkeleton::YMd => {
                DateFieldFormat::from_locale(tag).format_ymd(y, lt.month as u8, d as u8)
            }
            DateSkeleton::YMMMM => match layout {
                DateLayout::JaCjk | DateLayout::ZhCjk => format!("{y}年{m_standalone}"),
                DateLayout::KoCjk => format!("{y}년 {m_standalone}"),
                DateLayout::HuDot => format!("{y}. {m_standalone}"),
                DateLayout::LtYear => format!("{y} m. {m_standalone}"),
                DateLayout::DeConnector => format!("{m_standalone} de {y}"),
                _ => format!("{m_standalone} {y}"),
            },
            DateSkeleton::YMMMMd => match layout {
                DateLayout::EnUs => format!("{m_format} {d}, {y}"),
                DateLayout::EnGb | DateLayout::DayMonthYear | DateLayout::CommaWeekdayDmy => {
                    format!("{d} {m_format} {y}")
                }
                DateLayout::DotDay => format!("{d}. {m_format} {y}"),
                DateLayout::DeConnector => format!("{d} de {m_format} de {y}"),
                DateLayout::JaCjk | DateLayout::ZhCjk => format!("{y}年{}月{d}日", lt.month),
                DateLayout::KoCjk => format!("{y}년 {}월 {d}일", lt.month),
                DateLayout::HuDot => format!("{y}. {m_format} {d}."),
                DateLayout::LtYear => format!("{y} m. {m_format} {d} d."),
            },
            DateSkeleton::YMMMd => match layout {
                DateLayout::EnUs => format!("{m_abbr} {d}, {y}"),
                DateLayout::EnGb | DateLayout::DayMonthYear | DateLayout::CommaWeekdayDmy => {
                    format!("{d} {m_abbr} {y}")
                }
                DateLayout::DotDay => format!("{d}. {m_abbr} {y}"),
                DateLayout::DeConnector => format!("{d} {m_abbr} {y}"),
                DateLayout::JaCjk | DateLayout::ZhCjk => format!("{y}年{}月{d}日", lt.month),
                DateLayout::KoCjk => format!("{y}년 {}월 {d}일", lt.month),
                DateLayout::HuDot => format!("{y}. {m_abbr} {d}."),
                DateLayout::LtYear => format!("{y}-{:02}-{:02}", lt.month, d),
            },
            DateSkeleton::MMMd => match layout {
                DateLayout::EnUs => format!("{m_abbr} {d}"),
                DateLayout::DotDay => format!("{d}. {m_abbr}"),
                DateLayout::JaCjk | DateLayout::ZhCjk => format!("{}月{d}日", lt.month),
                DateLayout::KoCjk => format!("{}월 {d}일", lt.month),
                DateLayout::HuDot => format!("{m_abbr} {d}."),
                _ => format!("{d} {m_abbr}"),
            },
            DateSkeleton::MMMEd => match layout {
                DateLayout::EnUs => format!("{wd_abbr}, {m_abbr} {d}"),
                DateLayout::DotDay => format!("{wd_abbr}, {d}. {m_abbr}"),
                DateLayout::JaCjk => format!("{}月{d}日({wd_abbr})", lt.month),
                DateLayout::ZhCjk => format!("{}月{d}日{wd_abbr}", lt.month),
                DateLayout::KoCjk => format!("{}월 {d}일 ({wd_abbr})", lt.month),
                DateLayout::HuDot => format!("{m_abbr} {d}., {wd_abbr}"),
                DateLayout::DayMonthYear => format!("{wd_abbr} {d} {m_abbr}"),
                _ => format!("{wd_abbr}, {d} {m_abbr}"),
            },
            DateSkeleton::YMMMMEEEEd => match layout {
                DateLayout::EnUs => format!("{wd_wide}, {m_format} {d}, {y}"),
                DateLayout::DotDay => format!("{wd_wide}, {d}. {m_format} {y}"),
                DateLayout::DayMonthYear => format!("{wd_wide} {d} {m_format} {y}"),
                DateLayout::DeConnector => format!("{wd_wide}, {d} de {m_format} de {y}"),
                DateLayout::JaCjk => format!("{y}年{}月{d}日{wd_wide}", lt.month),
                DateLayout::ZhCjk => format!("{y}年{}月{d}日{wd_wide}", lt.month),
                DateLayout::KoCjk => format!("{y}년 {}월 {d}일 {wd_wide}", lt.month),
                DateLayout::HuDot => format!("{y}. {m_format} {d}., {wd_wide}"),
                DateLayout::LtYear => format!("{y} m. {m_format} {d} d., {wd_wide}"),
                DateLayout::EnGb | DateLayout::CommaWeekdayDmy => {
                    format!("{wd_wide}, {d} {m_format} {y}")
                }
            },
            DateSkeleton::EEEE => wd_wide.to_owned(),
            _ => String::new(),
        }
    };

    match skeleton {
        DateSkeleton::Jm => fmt_time(false, false),
        DateSkeleton::Jms => fmt_time(true, false),
        DateSkeleton::Hm => fmt_time(false, true),
        DateSkeleton::Hms => fmt_time(true, true),
        DateSkeleton::MMMEdJm => format!("{}, {}", date_part(DateSkeleton::MMMEd), fmt_time(false, false)),
        DateSkeleton::YMMMdJm => format!("{}, {}", date_part(DateSkeleton::YMMMd), fmt_time(false, false)),
        DateSkeleton::YMdJm => format!("{}, {}", date_part(DateSkeleton::YMd), fmt_time(false, false)),
        other => date_part(other),
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn format_relative(
    tag: &str,
    value: i64,
    unit: RelativeUnit,
    numeric: RelativeNumeric,
    plural_fn: impl FnOnce(u64) -> PluralCategory,
    num_fn: impl FnOnce(u64) -> String,
) -> String {
    let data = relative_data::lookup(tag);
    if numeric == RelativeNumeric::Auto
        && let Some(term) = data.auto_term(value, unit)
    {
        return term.to_owned();
    }
    let abs = value.unsigned_abs();
    let cat = plural_fn(abs);
    let num = num_fn(abs);
    let noun = data.unit_noun(unit, cat);
    let pattern = if value < 0 { data.past } else { data.future };
    pattern.replace("{0}", &num).replace("{u}", noun)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn month_names(tag: &str, width: NameWidth) -> [String; 12] {
    let (names, _) = names_data::lookup(tag);
    names_data::split_12(names.month_slice(width)).map(str::to_owned)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn weekday_names(tag: &str, width: NameWidth) -> [String; 7] {
    let (names, _) = names_data::lookup(tag);
    names_data::split_7(names.weekday_slice(width)).map(str::to_owned)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn day_periods(tag: &str) -> (String, String) {
    let (names, _) = names_data::lookup(tag);
    (names.am.to_owned(), names.pm.to_owned())
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn date_locale_data(tag: &str) -> DateLocaleData {
    let (names, layout) = names_data::lookup(tag);
    let (month_title_pattern, day_label_pattern) = match layout {
        DateLayout::EnUs => ("{month} {year}", "{weekday}, {month} {day}, {year}"),
        DateLayout::EnGb | DateLayout::CommaWeekdayDmy => {
            ("{month} {year}", "{weekday}, {day} {month} {year}")
        }
        DateLayout::DotDay => ("{month} {year}", "{weekday}, {day}. {month} {year}"),
        DateLayout::DayMonthYear => ("{month} {year}", "{weekday} {day} {month} {year}"),
        DateLayout::DeConnector => ("{month} de {year}", "{weekday}, {day} de {month} de {year}"),
        DateLayout::JaCjk => ("{year}年{month}", "{year}年{month}{day}日 ({weekday})"),
        DateLayout::ZhCjk => ("{year}年{month}", "{year}年{month}{day}日 {weekday}"),
        DateLayout::KoCjk => ("{year}년 {month}", "{year}년 {month} {day}일 {weekday}"),
        DateLayout::HuDot => ("{year}. {month}", "{year}. {month} {day}., {weekday}"),
        DateLayout::LtYear => ("{year} m. {month}", "{year} m. {month} {day} d., {weekday}"),
    };
    DateLocaleData {
        months: names_data::split_12(names.months_wide).map(Cow::Borrowed),
        months_short: names_data::split_12(names.months_abbr).map(Cow::Borrowed),
        months_format: names
            .months_format
            .map(|f| names_data::split_12(f).map(Cow::Borrowed)),
        weekdays_short: names_data::split_7(names.weekdays_short).map(Cow::Borrowed),
        weekdays_full: names_data::split_7(names.weekdays_wide).map(Cow::Borrowed),
        am: Cow::Borrowed(names.am),
        pm: Cow::Borrowed(names.pm),
        month_title_pattern: Cow::Borrowed(month_title_pattern),
        day_label_pattern: Cow::Borrowed(day_label_pattern),
        format_month_title: None,
        format_day_label: None,
    }
}