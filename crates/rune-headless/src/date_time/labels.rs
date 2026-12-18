//! Localizable display names and accessible labels for [`DatePicker`](super::DatePicker),
//! [`DateField`](super::DateField), [`TimeField`](super::TimeField), and
//! [`DateTimeField`](super::DateTimeField).

use std::borrow::Cow;
use std::fmt;
use std::rc::Rc;

use rune::locale::DateLocaleSource;

use super::calendar::CalendarMonth;
use super::machine::{DateSegment, DateTimeSegment, TimeSegment};
use super::picker::CalendarNavAction;
use super::value::{DateValue, Weekday};

mod range;
pub use range::{
    RangeAnchorAnnouncementFormatter, RangeCellDescriptionFormatter,
    RangeCommitAnnouncementFormatter, RangeGridStatusFormatter,
};
pub(crate) use range::{DEFAULT_RANGE_CANCELLED, default_range_cell_description};

/// Formatter producing a localized month-and-year heading (e.g. `"April 2026"` or `"2026年4月"`).
pub type MonthTitleFormatter = Rc<dyn Fn(CalendarMonth, &DateLabels) -> String>;

/// Formatter producing a localized full accessible day label
/// (e.g. `"Wednesday, April 15, 2026"` or `"2026年4月15日 (水曜日)"`).
pub type DayLabelFormatter = Rc<dyn Fn(DateValue, &DateLabels) -> String>;

/// Formatter producing the default accessible calendar grid name
/// (e.g. `"Calendar, April 2026"` or `"カレンダー, 2026年4月"`).
pub type GridLabelFormatter = Rc<dyn Fn(CalendarMonth, &DateLabels) -> String>;

/// Localizable display names, accessible labels, placeholders, and date/heading formatters for
/// [`DatePicker`](super::DatePicker), [`DateField`](super::DateField),
/// [`TimeField`](super::TimeField), and [`DateTimeField`](super::DateTimeField).
///
/// [`Default`] matches the built-in English strings verbatim so existing callers see no change.
///
/// ```
/// # use rune_headless::{CalendarMonth, DateLabels, DateValue};
/// let ja = DateLabels::new()
///     .months(["1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月"])
///     .weekdays_short(["日", "月", "火", "水", "木", "金", "土"])
///     .weekdays_full(["日曜日", "月曜日", "火曜日", "水曜日", "木曜日", "金曜日", "土曜日"])
///     .month_title_pattern("{year}年{month}")
///     .day_label_pattern("{year}年{month}{day}日 ({weekday})");
/// assert_eq!(ja.month_title(CalendarMonth::new(2026, 4).unwrap()), "2026年4月");
/// assert_eq!(ja.day_label(DateValue::new(2026, 4, 15).unwrap()), "2026年4月15日 (水曜日)");
/// ```
#[derive(Clone)]
pub struct DateLabels {
    months: [Cow<'static, str>; 12],
    months_short: [Cow<'static, str>; 12],
    weekdays_short: [Cow<'static, str>; 7],
    weekdays_full: [Cow<'static, str>; 7],
    prev_year: Cow<'static, str>,
    prev_month: Cow<'static, str>,
    next_month: Cow<'static, str>,
    next_year: Cow<'static, str>,
    calendar: Cow<'static, str>,
    choose_date: Cow<'static, str>,
    year: Cow<'static, str>,
    month: Cow<'static, str>,
    day: Cow<'static, str>,
    hour: Cow<'static, str>,
    minute: Cow<'static, str>,
    second: Cow<'static, str>,
    period: Cow<'static, str>,
    am: Cow<'static, str>,
    pm: Cow<'static, str>,
    empty: Cow<'static, str>,
    year_placeholder: Cow<'static, str>,
    month_placeholder: Cow<'static, str>,
    day_placeholder: Cow<'static, str>,
    time_placeholder: Cow<'static, str>,
    format_month_title: Option<MonthTitleFormatter>,
    format_day_label: Option<DayLabelFormatter>,
    format_grid_label: Option<GridLabelFormatter>,
    range: Option<Box<range::RangeLabels>>,
}

impl Default for DateLabels {
    fn default() -> Self {
        Self {
            months: [
                Cow::Borrowed("January"),
                Cow::Borrowed("February"),
                Cow::Borrowed("March"),
                Cow::Borrowed("April"),
                Cow::Borrowed("May"),
                Cow::Borrowed("June"),
                Cow::Borrowed("July"),
                Cow::Borrowed("August"),
                Cow::Borrowed("September"),
                Cow::Borrowed("October"),
                Cow::Borrowed("November"),
                Cow::Borrowed("December"),
            ],
            months_short: [
                Cow::Borrowed("Jan"),
                Cow::Borrowed("Feb"),
                Cow::Borrowed("Mar"),
                Cow::Borrowed("Apr"),
                Cow::Borrowed("May"),
                Cow::Borrowed("Jun"),
                Cow::Borrowed("Jul"),
                Cow::Borrowed("Aug"),
                Cow::Borrowed("Sep"),
                Cow::Borrowed("Oct"),
                Cow::Borrowed("Nov"),
                Cow::Borrowed("Dec"),
            ],
            weekdays_short: [
                Cow::Borrowed("Su"),
                Cow::Borrowed("Mo"),
                Cow::Borrowed("Tu"),
                Cow::Borrowed("We"),
                Cow::Borrowed("Th"),
                Cow::Borrowed("Fr"),
                Cow::Borrowed("Sa"),
            ],
            weekdays_full: [
                Cow::Borrowed("Sunday"),
                Cow::Borrowed("Monday"),
                Cow::Borrowed("Tuesday"),
                Cow::Borrowed("Wednesday"),
                Cow::Borrowed("Thursday"),
                Cow::Borrowed("Friday"),
                Cow::Borrowed("Saturday"),
            ],
            prev_year: Cow::Borrowed("Previous year"),
            prev_month: Cow::Borrowed("Previous month"),
            next_month: Cow::Borrowed("Next month"),
            next_year: Cow::Borrowed("Next year"),
            calendar: Cow::Borrowed("Calendar"),
            choose_date: Cow::Borrowed("Choose date"),
            year: Cow::Borrowed("Year"),
            month: Cow::Borrowed("Month"),
            day: Cow::Borrowed("Day"),
            hour: Cow::Borrowed("Hour"),
            minute: Cow::Borrowed("Minute"),
            second: Cow::Borrowed("Second"),
            period: Cow::Borrowed("AM/PM"),
            am: Cow::Borrowed("AM"),
            pm: Cow::Borrowed("PM"),
            empty: Cow::Borrowed("empty"),
            year_placeholder: Cow::Borrowed("----"),
            month_placeholder: Cow::Borrowed("--"),
            day_placeholder: Cow::Borrowed("--"),
            time_placeholder: Cow::Borrowed("--"),
            format_month_title: None,
            format_day_label: None,
            format_grid_label: None,
            range: None,
        }
    }
}

impl fmt::Debug for DateLabels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DateLabels")
            .field("months", &self.months)
            .field("months_short", &self.months_short)
            .field("weekdays_short", &self.weekdays_short)
            .field("weekdays_full", &self.weekdays_full)
            .field("prev_year", &self.prev_year)
            .field("prev_month", &self.prev_month)
            .field("next_month", &self.next_month)
            .field("next_year", &self.next_year)
            .field("calendar", &self.calendar)
            .field("choose_date", &self.choose_date)
            .field("year", &self.year)
            .field("month", &self.month)
            .field("day", &self.day)
            .field("hour", &self.hour)
            .field("minute", &self.minute)
            .field("second", &self.second)
            .field("period", &self.period)
            .field("am", &self.am)
            .field("pm", &self.pm)
            .field("empty", &self.empty)
            .field("year_placeholder", &self.year_placeholder)
            .field("month_placeholder", &self.month_placeholder)
            .field("day_placeholder", &self.day_placeholder)
            .field("time_placeholder", &self.time_placeholder)
            .field("format_month_title", &self.format_month_title.as_ref().map(|_| ".."))
            .field("format_day_label", &self.format_day_label.as_ref().map(|_| ".."))
            .field("format_grid_label", &self.format_grid_label.as_ref().map(|_| ".."))
            .field("range", &self.range)
            .finish()
    }
}

impl DateLabels {
    /// Creates default English labels matching the built-in date and time strings verbatim.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates localized calendar month names, weekday names, AM/PM labels, and heading/day
    /// formatters from a [`DateLocaleSource`] (such as `rune_i18n::I18n` or
    /// `rune_i18n::LocaleFormats`).
    ///
    /// Navigation button labels, segment accessible names, and placeholders retain their English
    /// defaults so callers can chain `.prev_month(...)`, `.next_month(...)`, etc. from their
    /// application's message catalog.
    pub fn from_locale(source: &(impl DateLocaleSource + ?Sized)) -> Self {
        let data = source.date_locale_data();
        let mut labels = Self::default()
            .months(data.months)
            .months_short(data.months_short)
            .weekdays_short(data.weekdays_short)
            .weekdays_full(data.weekdays_full)
            .am(data.am)
            .pm(data.pm);
        if let Some(fmt_title) = data.format_month_title {
            labels = labels
                .format_month_title(move |month, _labels| fmt_title(month.year, month.month));
        } else if !data.month_title_pattern.is_empty() {
            labels = labels.month_title_pattern(data.month_title_pattern);
        }
        if let Some(fmt_day) = data.format_day_label {
            labels = labels.format_day_label(move |date, _labels| {
                fmt_day(date.year(), date.month(), date.day())
            });
        } else if !data.day_label_pattern.is_empty() {
            if let Some(fmt_months) = data.months_format {
                let pattern = data.day_label_pattern;
                labels = labels.format_day_label(move |date, labels| {
                    let year = format!("{:04}", date.year());
                    let day = date.day().to_string();
                    let month_name = date
                        .month()
                        .checked_sub(1)
                        .and_then(|idx| fmt_months.get(usize::from(idx)))
                        .map_or("", |m| m.as_ref());
                    pattern
                        .replace("{weekday}", labels.weekday_full(date.weekday()))
                        .replace("{weekday_short}", labels.weekday_short(date.weekday()))
                        .replace("{month}", month_name)
                        .replace("{month_short}", labels.month_short_name(date.month()))
                        .replace("{day}", &day)
                        .replace("{year}", &year)
                });
            } else {
                labels = labels.day_label_pattern(data.day_label_pattern);
            }
        }
        labels
    }

    /// Sets full month names in January-to-December order (`1..=12`).
    pub fn months<S: Into<Cow<'static, str>>>(mut self, months: [S; 12]) -> Self {
        self.months = months.map(Into::into);
        self
    }

    /// Sets abbreviated month names in January-to-December order (`1..=12`).
    pub fn months_short<S: Into<Cow<'static, str>>>(mut self, months: [S; 12]) -> Self {
        self.months_short = months.map(Into::into);
        self
    }

    /// Sets short weekday column headers in Sunday-to-Saturday order (`[Sun, Mon, ..., Sat]`).
    pub fn weekdays_short<S: Into<Cow<'static, str>>>(mut self, days: [S; 7]) -> Self {
        self.weekdays_short = days.map(Into::into);
        self
    }

    /// Sets full weekday accessible names in Sunday-to-Saturday order (`[Sun, Mon, ..., Sat]`).
    pub fn weekdays_full<S: Into<Cow<'static, str>>>(mut self, days: [S; 7]) -> Self {
        self.weekdays_full = days.map(Into::into);
        self
    }

    /// Formats the calendar month heading from a template supporting `{month}`, `{month_short}`,
    /// and `{year}` (for example `"{month} {year}"`, `"{year}年{month}"`, or `"{month} de {year}"`).
    pub fn month_title_pattern(mut self, pattern: impl Into<Cow<'static, str>>) -> Self {
        let pattern = pattern.into();
        self.format_month_title = Some(Rc::new(move |month, labels| {
            let year = format!("{:04}", month.year);
            pattern
                .replace("{month}", labels.month_name(month.month))
                .replace("{month_short}", labels.month_short_name(month.month))
                .replace("{year}", &year)
        }));
        self
    }

    /// Supplies a custom formatter for the calendar month heading (`CalendarMonth` -> `String`).
    pub fn format_month_title(
        mut self,
        f: impl Fn(CalendarMonth, &DateLabels) -> String + 'static,
    ) -> Self {
        self.format_month_title = Some(Rc::new(f));
        self
    }

    /// Formats each calendar day cell's accessible name from a template supporting `{weekday}`,
    /// `{weekday_short}`, `{month}`, `{month_short}`, `{day}`, and `{year}` (for example
    /// `"{year}年{month}{day}日 ({weekday})"`).
    pub fn day_label_pattern(mut self, pattern: impl Into<Cow<'static, str>>) -> Self {
        let pattern = pattern.into();
        self.format_day_label = Some(Rc::new(move |date, labels| {
            let year = format!("{:04}", date.year());
            let day = date.day().to_string();
            pattern
                .replace("{weekday}", labels.weekday_full(date.weekday()))
                .replace("{weekday_short}", labels.weekday_short(date.weekday()))
                .replace("{month}", labels.month_name(date.month()))
                .replace("{month_short}", labels.month_short_name(date.month()))
                .replace("{day}", &day)
                .replace("{year}", &year)
        }));
        self
    }

    /// Supplies a custom formatter for each calendar day cell's accessible label.
    pub fn format_day_label(
        mut self,
        f: impl Fn(DateValue, &DateLabels) -> String + 'static,
    ) -> Self {
        self.format_day_label = Some(Rc::new(f));
        self
    }

    /// Accessible label for the previous-year navigation button (default `"Previous year"`).
    pub fn prev_year(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.prev_year = label.into();
        self
    }

    /// Accessible label for the previous-month navigation button (default `"Previous month"`).
    pub fn prev_month(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.prev_month = label.into();
        self
    }

    /// Accessible label for the next-month navigation button (default `"Next month"`).
    pub fn next_month(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.next_month = label.into();
        self
    }

    /// Accessible label for the next-year navigation button (default `"Next year"`).
    pub fn next_year(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.next_year = label.into();
        self
    }

    /// Prefix used in the default calendar grid accessible name (`"{calendar}, {month_title}"`;
    /// default `"Calendar"`).
    pub fn calendar(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.calendar = label.into();
        self
    }

    /// Supplies a custom formatter for the default calendar grid accessible name when
    /// [`DatePicker::label`](super::DatePicker::label) is not set.
    pub fn format_grid_label(
        mut self,
        f: impl Fn(CalendarMonth, &DateLabels) -> String + 'static,
    ) -> Self {
        self.format_grid_label = Some(Rc::new(f));
        self
    }

    /// Accessible label for the calendar popover trigger button and unnamed popover dialog
    /// (default `"Choose date"`).
    pub fn choose_date(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.choose_date = label.into();
        self
    }

    /// Accessible label for the year segment (`default "Year"`).
    pub fn year(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.year = label.into();
        self
    }

    /// Accessible label for the month segment (`default "Month"`).
    pub fn month(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.month = label.into();
        self
    }

    /// Accessible label for the day segment (`default "Day"`).
    pub fn day(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.day = label.into();
        self
    }

    /// Accessible label for the hour segment (`default "Hour"`).
    pub fn hour(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.hour = label.into();
        self
    }

    /// Accessible label for the minute segment (`default "Minute"`).
    pub fn minute(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.minute = label.into();
        self
    }

    /// Accessible label for the second segment (`default "Second"`).
    pub fn second(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.second = label.into();
        self
    }

    /// Accessible label for the 12-hour period segment (`default "AM/PM"`).
    pub fn period(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.period = label.into();
        self
    }

    /// Display and accessible value for the morning period in 12-hour fields (`default "AM"`).
    pub fn am(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.am = label.into();
        self
    }

    /// Display and accessible value for the afternoon/evening period in 12-hour fields (`default "PM"`).
    pub fn pm(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.pm = label.into();
        self
    }

    /// Accessible value text (`aria-valuetext`) announced for empty segments (`default "empty"`).
    pub fn empty(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.empty = label.into();
        self
    }

    /// Placeholder text drawn for an empty year segment (`default "----"`).
    pub fn year_placeholder(mut self, placeholder: impl Into<Cow<'static, str>>) -> Self {
        self.year_placeholder = placeholder.into();
        self
    }

    /// Placeholder text drawn for an empty month segment (`default "--"`).
    pub fn month_placeholder(mut self, placeholder: impl Into<Cow<'static, str>>) -> Self {
        self.month_placeholder = placeholder.into();
        self
    }

    /// Placeholder text drawn for an empty day segment (`default "--"`).
    pub fn day_placeholder(mut self, placeholder: impl Into<Cow<'static, str>>) -> Self {
        self.day_placeholder = placeholder.into();
        self
    }

    /// Placeholder text drawn for an empty time or period segment (`default "--"`).
    pub fn time_placeholder(mut self, placeholder: impl Into<Cow<'static, str>>) -> Self {
        self.time_placeholder = placeholder.into();
        self
    }

    /// Full localized month name for `month` (`1..=12`), or `""` if out of range.
    pub fn month_name(&self, month: u8) -> &str {
        match month.checked_sub(1).and_then(|idx| self.months.get(usize::from(idx))) {
            Some(name) => name,
            None => "",
        }
    }

    /// Abbreviated localized month name for `month` (`1..=12`), or `""` if out of range.
    pub fn month_short_name(&self, month: u8) -> &str {
        match month.checked_sub(1).and_then(|idx| self.months_short.get(usize::from(idx))) {
            Some(name) => name,
            None => "",
        }
    }

    /// Short localized weekday header text for `day`.
    pub fn weekday_short(&self, day: Weekday) -> &str {
        &self.weekdays_short[usize::from(day.num_days_from_sunday())]
    }

    /// Full localized weekday accessible name for `day`.
    pub fn weekday_full(&self, day: Weekday) -> &str {
        &self.weekdays_full[usize::from(day.num_days_from_sunday())]
    }

    /// Formats the calendar heading for `month`.
    pub fn month_title(&self, month: CalendarMonth) -> String {
        if let Some(f) = &self.format_month_title {
            return f(month, self);
        }
        format!("{} {:04}", self.month_name(month.month), month.year)
    }

    /// Formats the accessible label for calendar day cell `date`.
    pub fn day_label(&self, date: DateValue) -> String {
        if let Some(f) = &self.format_day_label {
            return f(date, self);
        }
        format!(
            "{}, {} {}, {:04}",
            self.weekday_full(date.weekday()),
            self.month_name(date.month()),
            date.day(),
            date.year(),
        )
    }

    /// Accessible label for header navigation `action`.
    pub fn nav_label(&self, action: CalendarNavAction) -> &str {
        match action {
            CalendarNavAction::PrevYear => &self.prev_year,
            CalendarNavAction::PrevMonth => &self.prev_month,
            CalendarNavAction::NextMonth => &self.next_month,
            CalendarNavAction::NextYear => &self.next_year,
        }
    }

    /// Configured calendar prefix label (default `"Calendar"`).
    pub fn calendar_label(&self) -> &str {
        &self.calendar
    }

    /// Formats the default accessible name for the calendar grid displaying `month`.
    pub fn grid_label(&self, month: CalendarMonth) -> String {
        if let Some(f) = &self.format_grid_label {
            return f(month, self);
        }
        format!("{}, {}", self.calendar, self.month_title(month))
    }

    /// Accessible label for the calendar trigger button and unnamed popover dialog.
    pub fn choose_date_label(&self) -> &str {
        &self.choose_date
    }

    /// Accessible label for a date segment (`Year`, `Month`, or `Day`).
    pub fn date_segment_label(&self, seg: DateSegment) -> &str {
        match seg {
            DateSegment::Year => &self.year,
            DateSegment::Month => &self.month,
            DateSegment::Day => &self.day,
        }
    }

    /// Accessible label for a time segment (`Hour`, `Minute`, `Second`, or `Period`).
    pub fn time_segment_label(&self, seg: TimeSegment) -> &str {
        match seg {
            TimeSegment::Hour => &self.hour,
            TimeSegment::Minute => &self.minute,
            TimeSegment::Second => &self.second,
            TimeSegment::Period => &self.period,
        }
    }

    /// Accessible label for a combined date-time segment.
    pub fn date_time_segment_label(&self, seg: DateTimeSegment) -> &str {
        match seg {
            DateTimeSegment::Date(d) => self.date_segment_label(d),
            DateTimeSegment::Time(t) => self.time_segment_label(t),
        }
    }

    /// Morning period label in 12-hour mode (default `"AM"`).
    pub fn am_label(&self) -> &str {
        &self.am
    }

    /// Afternoon/evening period label in 12-hour mode (default `"PM"`).
    pub fn pm_label(&self) -> &str {
        &self.pm
    }

    /// Accessible value announced for empty segments (default `"empty"`).
    pub fn empty_value(&self) -> &str {
        &self.empty
    }

    /// Placeholder text for an empty date segment.
    pub fn date_placeholder(&self, seg: DateSegment) -> &str {
        match seg {
            DateSegment::Year => &self.year_placeholder,
            DateSegment::Month => &self.month_placeholder,
            DateSegment::Day => &self.day_placeholder,
        }
    }

    /// Placeholder text for an empty time or period segment.
    pub fn time_placeholder_text(&self) -> &str {
        &self.time_placeholder
    }
}
