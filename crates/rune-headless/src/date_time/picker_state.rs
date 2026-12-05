//! Explicit state machine for [`DatePicker`](super::DatePicker) and the calendar popover shared
//! between [`DateField`](super::DateField) and [`DateTimeField`](super::DateTimeField).

use rune::machine::Effects;

use super::calendar::{
    CalendarMonth, DEFAULT_ANCHOR_DATE, DateConstraints, MAX_CIVIL_DATE, MIN_CIVIL_DATE,
    end_of_week, start_of_week,
};
use super::machine::next_field_id;
use super::value::{DateValue, Weekday, clamp_year};

/// Focus phase of a [`DatePickerState`].
///
/// Both variants carry the roving-tabindex `focused` date so keyboard navigation always has a
/// valid anchor day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DatePickerPhase {
    /// No day cell currently holds keyboard focus; `focused` is the roving Tab stop.
    Idle { focused: DateValue },
    /// The day cell for `focused` currently holds keyboard focus.
    Focused { focused: DateValue },
}

impl DatePickerPhase {
    /// The roving-tabindex / currently focused date.
    pub const fn focused(self) -> DateValue {
        match self {
            DatePickerPhase::Idle { focused } | DatePickerPhase::Focused { focused } => focused,
        }
    }

    /// Whether a day cell in the grid currently holds keyboard focus.
    pub const fn is_focused(self) -> bool {
        matches!(self, DatePickerPhase::Focused { .. })
    }
}

/// Input events for [`DatePickerState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DatePickerEvent {
    /// Focus arrived on a day cell.
    CellFocused(DateValue),
    /// Focus left a day cell.
    CellBlurred(DateValue),
    /// Move focused date by signed `days` (Left `-1`, Right `+1`, Up `-7`, Down `+7`).
    MoveDays(i32),
    /// Shift the calendar by signed `delta` months (`focus_cell` moves focus to the target day).
    MoveMonths { delta: i32, focus_cell: bool },
    /// Shift the calendar by signed `delta` years (`focus_cell` moves focus to the target day).
    MoveYears { delta: i32, focus_cell: bool },
    /// Jump focused date to the first day of its week (`Home`).
    StartOfWeek,
    /// Jump focused date to the last day of its week (`End`).
    EndOfWeek,
    /// Attempt to select `date` (via click, `Enter`, or `Space`).
    Select(DateValue),
    /// Dismiss request (`Escape`).
    Escape,
}

/// Side effects returned by [`DatePickerState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DatePickerEffect {
    /// Move keyboard focus to the grid cell for this date.
    FocusDate(DateValue),
    /// The user selected a valid, enabled date.
    Selected(DateValue),
    /// The user pressed Escape to dismiss the picker.
    Dismiss,
}

/// State for a standalone [`DatePicker`](super::DatePicker) month calendar.
#[derive(Clone, Debug)]
pub struct DatePickerState {
    pub(crate) id: u64,
    view: CalendarMonth,
    selected: Option<DateValue>,
    phase: DatePickerPhase,
}

impl Default for DatePickerState {
    fn default() -> Self {
        DatePickerState::new(None)
    }
}

impl DatePickerState {
    /// Creates a picker initialized with `selected`. When `Some(d)`, the displayed month and
    /// roving focus start on `d`; when `None`, they start on `2026-01-01` (use
    /// [`Self::for_month`] or [`Self::with_focus`] to open on a specific month/day).
    pub fn new(selected: Option<DateValue>) -> DatePickerState {
        let anchor = selected.unwrap_or(DEFAULT_ANCHOR_DATE);
        DatePickerState::with_focus(selected, anchor)
    }

    /// Creates an unselected picker displaying `year`/`month` (clamped to valid civil bounds).
    pub fn for_month(year: i32, month: u8) -> DatePickerState {
        let y = clamp_year(year);
        let m = month.clamp(1, 12);
        let anchor = DateValue::new(y, m, 1).unwrap_or(DEFAULT_ANCHOR_DATE);
        DatePickerState::with_focus(None, anchor)
    }

    /// Creates a picker with `selected` and roving focus starting at `focused`.
    pub fn with_focus(selected: Option<DateValue>, focused: DateValue) -> DatePickerState {
        DatePickerState {
            id: next_field_id(),
            view: CalendarMonth::from_date(focused),
            selected,
            phase: DatePickerPhase::Idle { focused },
        }
    }

    /// Unique per-instance identifier used to build default calendar keys (`"date-picker-{id}"`).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The currently selected date, if any.
    pub fn selected(&self) -> Option<DateValue> {
        self.selected
    }

    /// The currently displayed calendar month.
    pub fn view_month(&self) -> CalendarMonth {
        self.view
    }

    /// Displayed year (`1..=9999`).
    pub fn year(&self) -> i32 {
        self.view.year
    }

    /// Displayed month (`1..=12`).
    pub fn month(&self) -> u8 {
        self.view.month
    }

    /// The roving-tabindex / focused date in the calendar.
    pub fn focused(&self) -> DateValue {
        self.phase.focused()
    }

    /// Current focus phase.
    pub fn phase(&self) -> DatePickerPhase {
        self.phase
    }

    /// Whether a day cell currently holds keyboard focus.
    pub fn is_focused(&self) -> bool {
        self.phase.is_focused()
    }

    /// Programmatically sets the selected date, syncing the displayed month and focused day
    /// when `Some(d)`.
    pub fn set_selected(&mut self, date: Option<DateValue>) {
        self.selected = date;
        if let Some(d) = date {
            self.view = CalendarMonth::from_date(d);
            self.set_focused_date(d);
        }
    }

    /// Navigates the displayed calendar to `year`/`month` (clamped), keeping the focused day of
    /// month clamped to the new month's length.
    pub fn set_view_month(&mut self, year: i32, month: u8) {
        let y = clamp_year(year);
        let m = month.clamp(1, 12);
        self.view = CalendarMonth { year: y, month: m };
        let max_d = DateValue::days_in_month(y, m);
        let d = self.focused().day().min(max_d);
        if let Some(next) = DateValue::new(y, m, d) {
            self.set_focused_date(next);
        }
    }

    /// Moves roving focus to `date` and syncs the displayed month to contain it.
    pub fn focus_date(&mut self, date: DateValue) {
        self.view = CalendarMonth::from_date(date);
        self.set_focused_date(date);
    }

    fn set_focused_date(&mut self, date: DateValue) {
        self.phase = match self.phase {
            DatePickerPhase::Idle { .. } => DatePickerPhase::Idle { focused: date },
            DatePickerPhase::Focused { .. } => DatePickerPhase::Focused { focused: date },
        };
    }

    /// Advances the calendar state machine on `event` under optional `min`/`max` bounds.
    pub fn step(
        &mut self,
        event: DatePickerEvent,
        first_day_of_week: Weekday,
        min: Option<DateValue>,
        max: Option<DateValue>,
    ) -> Effects<DatePickerEffect> {
        let constraints = DateConstraints::normalized(min, max, None);
        self.step_with_constraints(event, first_day_of_week, &constraints)
    }

    pub(crate) fn step_with_constraints(
        &mut self,
        event: DatePickerEvent,
        first_day_of_week: Weekday,
        constraints: &DateConstraints,
    ) -> Effects<DatePickerEffect> {
        match event {
            DatePickerEvent::CellFocused(date) => {
                self.view = CalendarMonth::from_date(date);
                self.phase = DatePickerPhase::Focused { focused: date };
                Effects::none()
            }
            DatePickerEvent::CellBlurred(date) => {
                if self.phase == (DatePickerPhase::Focused { focused: date }) {
                    self.phase = DatePickerPhase::Idle { focused: date };
                }
                Effects::none()
            }
            DatePickerEvent::MoveDays(days) => {
                let raw = self
                    .focused()
                    .add_days(days)
                    .unwrap_or(if days < 0 { MIN_CIVIL_DATE } else { MAX_CIVIL_DATE });
                let target = constraints.clamp(raw);
                self.view = CalendarMonth::from_date(target);
                self.phase = DatePickerPhase::Focused { focused: target };
                Effects::one(DatePickerEffect::FocusDate(target))
            }
            DatePickerEvent::MoveMonths { delta, focus_cell } => {
                let base = if focus_cell {
                    self.focused()
                } else {
                    let max_d = DateValue::days_in_month(self.view.year, self.view.month);
                    let d = self.focused().day().min(max_d);
                    DateValue::new(self.view.year, self.view.month, d)
                        .unwrap_or(self.view.first_day())
                };
                let raw = base
                    .add_months(delta)
                    .unwrap_or(if delta < 0 { MIN_CIVIL_DATE } else { MAX_CIVIL_DATE });
                let target = constraints.clamp(raw);
                self.view = CalendarMonth::from_date(target);
                if focus_cell {
                    self.phase = DatePickerPhase::Focused { focused: target };
                    Effects::one(DatePickerEffect::FocusDate(target))
                } else {
                    self.set_focused_date(target);
                    Effects::none()
                }
            }
            DatePickerEvent::MoveYears { delta, focus_cell } => {
                let base = if focus_cell {
                    self.focused()
                } else {
                    let max_d = DateValue::days_in_month(self.view.year, self.view.month);
                    let d = self.focused().day().min(max_d);
                    DateValue::new(self.view.year, self.view.month, d)
                        .unwrap_or(self.view.first_day())
                };
                let raw = base
                    .add_years(delta)
                    .unwrap_or(if delta < 0 { MIN_CIVIL_DATE } else { MAX_CIVIL_DATE });
                let target = constraints.clamp(raw);
                self.view = CalendarMonth::from_date(target);
                if focus_cell {
                    self.phase = DatePickerPhase::Focused { focused: target };
                    Effects::one(DatePickerEffect::FocusDate(target))
                } else {
                    self.set_focused_date(target);
                    Effects::none()
                }
            }
            DatePickerEvent::StartOfWeek => {
                let target = constraints.clamp(start_of_week(self.focused(), first_day_of_week));
                self.view = CalendarMonth::from_date(target);
                self.phase = DatePickerPhase::Focused { focused: target };
                Effects::one(DatePickerEffect::FocusDate(target))
            }
            DatePickerEvent::EndOfWeek => {
                let target = constraints.clamp(end_of_week(self.focused(), first_day_of_week));
                self.view = CalendarMonth::from_date(target);
                self.phase = DatePickerPhase::Focused { focused: target };
                Effects::one(DatePickerEffect::FocusDate(target))
            }
            DatePickerEvent::Select(date) => {
                if constraints.is_disabled(date) {
                    return Effects::none();
                }
                self.selected = Some(date);
                self.view = CalendarMonth::from_date(date);
                self.phase = DatePickerPhase::Focused { focused: date };
                Effects::one(DatePickerEffect::Selected(date))
            }
            DatePickerEvent::Escape => Effects::one(DatePickerEffect::Dismiss),
        }
    }
}

/// Popover phase for a field with an attached calendar picker
/// ([`DateFieldState`](super::DateFieldState) and [`DateTimeFieldState`](super::DateTimeFieldState)).
///
/// Only [`Self::Open`] carries a [`DatePickerState`], so closing drops stale navigation state.
#[derive(Clone, Debug, Default)]
pub enum DatePopoverPhase {
    #[default]
    Closed,
    Open(DatePickerState),
}

impl DatePopoverPhase {
    /// Whether the calendar popover is open.
    pub fn is_open(&self) -> bool {
        matches!(self, DatePopoverPhase::Open(_))
    }

    /// Reference to the open [`DatePickerState`], if open.
    pub fn picker(&self) -> Option<&DatePickerState> {
        match self {
            DatePopoverPhase::Open(p) => Some(p),
            DatePopoverPhase::Closed => None,
        }
    }

    /// Mutable reference to the open [`DatePickerState`], if open.
    pub fn picker_mut(&mut self) -> Option<&mut DatePickerState> {
        match self {
            DatePopoverPhase::Open(p) => Some(p),
            DatePopoverPhase::Closed => None,
        }
    }

    pub(crate) fn open(
        &mut self,
        selected: Option<DateValue>,
        today: Option<DateValue>,
        min: Option<DateValue>,
        max: Option<DateValue>,
    ) -> DateValue {
        let constraints = DateConstraints::normalized(min, max, None);
        let anchor = constraints.clamp(selected.or(today).unwrap_or(DEFAULT_ANCHOR_DATE));
        *self = DatePopoverPhase::Open(DatePickerState::with_focus(selected, anchor));
        anchor
    }

    pub(crate) fn close(&mut self) {
        *self = DatePopoverPhase::Closed;
    }
}
