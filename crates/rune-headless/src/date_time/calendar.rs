//! Pure proleptic Gregorian month-grid math and date-range constraints for
//! [`DatePicker`](super::DatePicker) and [`DateField`](super::DateField).

use std::fmt::Write as _;
use std::rc::Rc;

use super::labels::DateLabels;
use super::picker_state::DatePickerEvent;
use super::range::{DateRange, RangeRole};
use super::value::{DateValue, MAX_YEAR, MIN_YEAR, Weekday};

/// Predicate for disabling individual dates (for example weekends or holidays).
pub(crate) type DisabledDateFn = Rc<dyn Fn(DateValue) -> bool>;

/// Default reference date when an empty picker or field opens with neither a selection nor a
/// `today` value.
pub(crate) const DEFAULT_ANCHOR_DATE: DateValue = match DateValue::new(2026, 1, 1) {
    Some(d) => d,
    None => unreachable!(),
};

/// Earliest representable civil date (`0001-01-01`).
pub(crate) const MIN_CIVIL_DATE: DateValue = match DateValue::new(MIN_YEAR, 1, 1) {
    Some(d) => d,
    None => unreachable!(),
};

/// Latest representable civil date (`9999-12-31`).
pub(crate) const MAX_CIVIL_DATE: DateValue = match DateValue::new(MAX_YEAR, 12, 31) {
    Some(d) => d,
    None => unreachable!(),
};

/// A validated calendar month (`year` in `1..=9999`, `month` in `1..=12`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CalendarMonth {
    pub year: i32,
    pub month: u8,
}

impl CalendarMonth {
    /// Creates a validated `CalendarMonth`, returning `None` if `year` is outside `1..=9999` or
    /// `month` is outside `1..=12`.
    pub const fn new(year: i32, month: u8) -> Option<CalendarMonth> {
        if year < MIN_YEAR || year > MAX_YEAR || month < 1 || month > 12 {
            return None;
        }
        Some(CalendarMonth { year, month })
    }

    /// Returns the month containing `date`.
    pub const fn from_date(date: DateValue) -> CalendarMonth {
        CalendarMonth { year: date.year(), month: date.month() }
    }

    /// First day of this month.
    pub const fn first_day(self) -> DateValue {
        match DateValue::new(self.year, self.month, 1) {
            Some(d) => d,
            None => MIN_CIVIL_DATE,
        }
    }

    /// Last day of this month (`28..=31`).
    pub const fn last_day(self) -> DateValue {
        let max_d = DateValue::days_in_month(self.year, self.month);
        match DateValue::new(self.year, self.month, max_d) {
            Some(d) => d,
            None => MIN_CIVIL_DATE,
        }
    }

    /// Shifts this month by signed `delta` months, returning `None` if the result falls outside
    /// `0001-01..=9999-12`.
    pub const fn add_months(self, delta: i32) -> Option<CalendarMonth> {
        let total = (self.year as i64) * 12 + (self.month as i64 - 1) + (delta as i64);
        let next_year = total.div_euclid(12);
        if next_year < MIN_YEAR as i64 || next_year > MAX_YEAR as i64 {
            return None;
        }
        let next_month = (total.rem_euclid(12) + 1) as u8;
        Some(CalendarMonth { year: next_year as i32, month: next_month })
    }

    /// Shifts this month by signed `delta` years, returning `None` if the result falls outside
    /// `0001-01..=9999-12`.
    pub const fn add_years(self, delta: i32) -> Option<CalendarMonth> {
        let next_year = (self.year as i64) + (delta as i64);
        if next_year < MIN_YEAR as i64 || next_year > MAX_YEAR as i64 {
            return None;
        }
        Some(CalendarMonth { year: next_year as i32, month: self.month })
    }

    /// Formatted heading such as `"April 2026"`.
    pub fn title(self) -> String {
        let name = DateValue::month_name(self.month);
        // Month name, a space, and a zero-padded year of at least four digits.
        let mut out = String::with_capacity(name.len() + 6);
        out.push_str(name);
        write!(out, " {:04}", self.year).ok();
        out
    }

    /// Formatted heading using localized `labels` (for example `"April 2026"` or `"2026年4月"`).
    pub fn title_with(self, labels: &DateLabels) -> String {
        labels.month_title(self)
    }
}

/// One cell in a [`MonthGrid`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CalendarDay {
    /// The civil date shown in this cell.
    pub date: DateValue,
    /// `true` when `date` belongs to the grid's primary month; `false` for leading/trailing days
    /// from the adjacent months.
    pub in_month: bool,
}

/// A 6-row x 7-column calendar month matrix aligned to `first_day_of_week`.
///
/// Using a fixed 6 weeks keeps calendar height constant when paging between months. Cells are
/// `None` only before `0001-01-01` or after `9999-12-31`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonthGrid {
    pub month: CalendarMonth,
    pub first_day_of_week: Weekday,
    pub weekdays: [Weekday; 7],
    pub weeks: [[Option<CalendarDay>; 7]; 6],
}

impl MonthGrid {
    /// Builds the 6 x 7 calendar grid for `month` starting each week on `first_day_of_week`.
    pub const fn build(month: CalendarMonth, first_day_of_week: Weekday) -> MonthGrid {
        let first_idx = first_day_of_week.num_days_from_sunday();
        let weekdays = [
            Weekday::from_sunday_index(first_idx),
            Weekday::from_sunday_index(first_idx + 1),
            Weekday::from_sunday_index(first_idx + 2),
            Weekday::from_sunday_index(first_idx + 3),
            Weekday::from_sunday_index(first_idx + 4),
            Weekday::from_sunday_index(first_idx + 5),
            Weekday::from_sunday_index(first_idx + 6),
        ];

        let first = month.first_day();
        let first_wd = first.weekday().num_days_from_sunday();
        let leading = ((first_wd + 7 - first_idx) % 7) as i32;

        let mut weeks = [[None; 7]; 6];
        let mut row = 0;
        while row < 6 {
            let mut col = 0;
            while col < 7 {
                let offset = (row * 7 + col) as i32 - leading;
                if let Some(date) = first.add_days(offset) {
                    let in_month = date.year() == month.year && date.month() == month.month;
                    weeks[row][col] = Some(CalendarDay { date, in_month });
                }
                col += 1;
            }
            row += 1;
        }

        MonthGrid { month, first_day_of_week, weekdays, weeks }
    }

    /// Returns whether `date` appears anywhere in this 6 x 7 grid.
    pub fn contains(&self, date: DateValue) -> bool {
        self.weeks
            .iter()
            .flatten()
            .any(|cell| cell.is_some_and(|day| day.date == date))
    }
}

/// First day of the week containing `date`, clamped to `0001-01-01`.
pub const fn start_of_week(date: DateValue, first_day_of_week: Weekday) -> DateValue {
    let wd = date.weekday().num_days_from_sunday();
    let start = first_day_of_week.num_days_from_sunday();
    let offset = ((wd + 7 - start) % 7) as i32;
    match date.add_days(-offset) {
        Some(d) => d,
        None => MIN_CIVIL_DATE,
    }
}

/// Last day of the week containing `date`, clamped to `9999-12-31`.
pub const fn end_of_week(date: DateValue, first_day_of_week: Weekday) -> DateValue {
    let wd = date.weekday().num_days_from_sunday();
    let start = first_day_of_week.num_days_from_sunday();
    let offset = (6 - ((wd + 7 - start) % 7)) as i32;
    match date.add_days(offset) {
        Some(d) => d,
        None => MAX_CIVIL_DATE,
    }
}

/// Maximum inclusive span (in days, ~10 years) scanned synchronously when
/// `allow_disabled_in_range(false)` is paired with a custom [`DisabledDateFn`] predicate.
/// Wider spans fail closed so hover and keyboard previews cannot stall the UI thread; when no
/// custom predicate is set (only `min`/`max` bounds), spans of any length validate in `O(1)`.
pub(crate) const MAX_DISABLED_SCAN_DAYS: u32 = 3_660;

/// Normalized inclusive `min`/`max` bounds and optional custom disabled-date predicate.
#[derive(Clone, Default)]
pub(crate) struct DateConstraints {
    pub min: Option<DateValue>,
    pub max: Option<DateValue>,
    pub disabled: Option<DisabledDateFn>,
    pub min_span: Option<u32>,
    pub max_span: Option<u32>,
    pub disallow_disabled_in_range: bool,
}

impl DateConstraints {
    pub(crate) fn normalized(
        min: Option<DateValue>,
        max: Option<DateValue>,
        disabled: Option<DisabledDateFn>,
    ) -> DateConstraints {
        let (min, max) = match (min, max) {
            (Some(lo), Some(hi)) if lo > hi => (Some(lo), Some(lo)),
            other => other,
        };
        DateConstraints {
            min,
            max,
            disabled,
            min_span: None,
            max_span: None,
            disallow_disabled_in_range: false,
        }
    }

    pub(crate) fn with_range_rules(
        mut self,
        min_span: Option<u32>,
        max_span: Option<u32>,
        allow_disabled_in_range: bool,
    ) -> DateConstraints {
        let (min_span, max_span) = match (min_span.map(|n| n.max(1)), max_span.map(|n| n.max(1))) {
            (Some(lo), Some(hi)) if lo > hi => (Some(lo), Some(lo)),
            other => other,
        };
        self.min_span = min_span;
        self.max_span = max_span;
        self.disallow_disabled_in_range = !allow_disabled_in_range;
        self
    }

    pub(crate) fn is_valid_range_end(&self, anchor: DateValue, end: DateValue) -> bool {
        if !self.in_bounds(anchor) || !self.in_bounds(end) {
            return false;
        }
        let range = DateRange::new(anchor, end);
        let span = range.len_days();
        if self.min_span.is_some_and(|lo| span < lo) || self.max_span.is_some_and(|hi| span > hi) {
            return false;
        }
        let Some(f) = &self.disabled else {
            return true;
        };
        if self.disallow_disabled_in_range && span > MAX_DISABLED_SCAN_DAYS {
            return false;
        }
        if f(anchor) || (end != anchor && f(end)) {
            return false;
        }
        if self.disallow_disabled_in_range && span > 2 {
            let mut cur = range.start;
            while let Some(next) = cur.add_days(1)
                && next < range.end
            {
                if f(next) {
                    return false;
                }
                cur = next;
            }
        }
        true
    }

    pub(crate) fn is_bounded(&self) -> bool {
        self.min.is_some() || self.max.is_some()
    }

    pub(crate) fn in_bounds(&self, date: DateValue) -> bool {
        self.min.is_none_or(|lo| date >= lo) && self.max.is_none_or(|hi| date <= hi)
    }

    pub(crate) fn is_disabled(&self, date: DateValue) -> bool {
        !self.in_bounds(date) || self.disabled.as_ref().is_some_and(|f| f(date))
    }

    pub(crate) fn clamp(&self, date: DateValue) -> DateValue {
        let mut out = date;
        if let Some(lo) = self.min && out < lo {
            out = lo;
        }
        if let Some(hi) = self.max && out > hi {
            out = hi;
        }
        out
    }

    pub(crate) fn can_go_prev_month(&self, month: CalendarMonth) -> bool {
        month
            .add_months(-1)
            .is_some_and(|prev| self.min.is_none_or(|lo| prev.last_day() >= lo))
    }

    pub(crate) fn can_go_next_month(&self, month: CalendarMonth) -> bool {
        month
            .add_months(1)
            .is_some_and(|next| self.max.is_none_or(|hi| next.first_day() <= hi))
    }

    pub(crate) fn can_go_prev_year(&self, month: CalendarMonth) -> bool {
        month
            .add_years(-1)
            .is_some_and(|prev| self.min.is_none_or(|lo| prev.last_day() >= lo))
    }

    pub(crate) fn can_go_next_year(&self, month: CalendarMonth) -> bool {
        month
            .add_years(1)
            .is_some_and(|next| self.max.is_none_or(|hi| next.first_day() <= hi))
    }
}

/// Deterministic element key for a day cell inside a calendar keyed `prefix`.
pub fn day_key(prefix: &str, date: DateValue) -> String {
    format!("{prefix}-day-{:04}-{:02}-{:02}", date.year(), date.month(), date.day())
}

/// Which header navigation button is being rendered by [`DatePicker::render_nav`](super::DatePicker::render_nav).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CalendarNavAction {
    PrevYear,
    PrevMonth,
    NextMonth,
    NextYear,
}

impl CalendarNavAction {
    /// Key suffix appended after the calendar prefix (`"prev-year"`, `"prev-month"`, etc.).
    pub const fn key_suffix(self) -> &'static str {
        match self {
            CalendarNavAction::PrevYear => "prev-year",
            CalendarNavAction::PrevMonth => "prev-month",
            CalendarNavAction::NextMonth => "next-month",
            CalendarNavAction::NextYear => "next-year",
        }
    }

    /// Accessible label (`"Previous year"`, `"Previous month"`, `"Next month"`, `"Next year"`).
    pub const fn label(self) -> &'static str {
        match self {
            CalendarNavAction::PrevYear => "Previous year",
            CalendarNavAction::PrevMonth => "Previous month",
            CalendarNavAction::NextMonth => "Next month",
            CalendarNavAction::NextYear => "Next year",
        }
    }

    /// Plain fallback text label used when no custom [`DatePicker::render_nav`](super::DatePicker::render_nav) slot is set.
    pub const fn default_text(self) -> &'static str {
        match self {
            CalendarNavAction::PrevYear => "<<",
            CalendarNavAction::PrevMonth => "<",
            CalendarNavAction::NextMonth => ">",
            CalendarNavAction::NextYear => ">>",
        }
    }

    pub(super) const fn event(self) -> DatePickerEvent {
        match self {
            CalendarNavAction::PrevYear => {
                DatePickerEvent::MoveYears { delta: -1, focus_cell: false }
            }
            CalendarNavAction::PrevMonth => {
                DatePickerEvent::MoveMonths { delta: -1, focus_cell: false }
            }
            CalendarNavAction::NextMonth => {
                DatePickerEvent::MoveMonths { delta: 1, focus_cell: false }
            }
            CalendarNavAction::NextYear => {
                DatePickerEvent::MoveYears { delta: 1, focus_cell: false }
            }
        }
    }
}

/// Snapshot passed to [`DatePicker::render_nav`](super::DatePicker::render_nav).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalendarNavState<'a> {
    /// Navigation action (`PrevYear`, `PrevMonth`, `NextMonth`, or `NextYear`).
    pub action: CalendarNavAction,
    /// Accessible button label.
    pub label: &'a str,
    /// Whether the target month/year lies within configured `min`/`max` bounds.
    pub enabled: bool,
    /// Whether the whole calendar widget is disabled.
    pub widget_disabled: bool,
    /// Effective interactivity (`enabled && !widget_disabled`).
    pub active: bool,
}

/// Snapshot passed to [`DatePicker::render_weekday`](super::DatePicker::render_weekday).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalendarWeekdayState {
    /// Weekday represented by this column.
    pub weekday: Weekday,
    /// Zero-based column index (`0..7`).
    pub col_index: usize,
    /// One-based ARIA column index (`1..=7`).
    pub aria_col_index: usize,
}

/// Snapshot passed to [`DatePicker::render_day`](super::DatePicker::render_day).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalendarDayState {
    /// Civil date and `in_month` flag for this cell.
    pub day: CalendarDay,
    /// One-based ARIA row index (`2..=7`, row `1` is the weekday header row).
    pub row_index: usize,
    /// One-based ARIA column index (`1..=7`).
    pub column_index: usize,
    /// Whether `day.date` is selected (single selected date, committed range member, or pending
    /// range anchor).
    pub selected: bool,
    /// Position of `day.date` within the committed or previewed [`DateRange`](super::DateRange) (`RangeRole::None`
    /// in single-date mode or outside any active range).
    pub range_role: RangeRole,
    /// `true` when `range_role` represents a live hover/focus preview before the second pick
    /// commits the range.
    pub range_preview: bool,
    /// Whether `day.date` equals the configured `today` date (`aria-current="date"`).
    pub today: bool,
    /// Whether this individual day is out of bounds or rejected by `is_disabled`.
    pub day_disabled: bool,
    /// Whether the entire calendar widget is disabled.
    pub widget_disabled: bool,
    /// Whether this day is the roving `tabindex="0"` stop inside the grid.
    pub roving: bool,
}

impl CalendarDayState {
    /// Whether this day falls inside the committed or previewed range (`range_role != None`).
    pub const fn in_range(self) -> bool {
        self.range_role.is_in_range()
    }

    /// Whether this day starts the active range (`Start` or `Single`).
    pub const fn is_range_start(self) -> bool {
        self.range_role.is_start()
    }

    /// Whether this day ends the active range (`End` or `Single`).
    pub const fn is_range_end(self) -> bool {
        self.range_role.is_end()
    }
}

