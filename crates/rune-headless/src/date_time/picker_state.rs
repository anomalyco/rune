//! Explicit state machine for [`DatePicker`](super::DatePicker) and the calendar popover shared
//! between [`DateField`](super::DateField) and [`DateTimeField`](super::DateTimeField).

use rune::machine::Effects;

use super::calendar::{
    CalendarMonth, DEFAULT_ANCHOR_DATE, DateConstraints, MAX_CIVIL_DATE, MIN_CIVIL_DATE,
    end_of_week, start_of_week,
};
use super::machine::next_field_id;
use super::range::{CalendarRangeState, DateRange, DateSelectionMode};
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
    /// Pointer entered a day cell (updates live range preview in [`DateSelectionMode::Range`]).
    CellHovered(DateValue),
    /// Pointer left a day cell (clears live hover preview if matching).
    CellUnhovered(DateValue),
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
    /// Dismiss request (`Escape`), or cancel an in-progress range anchor in range mode.
    Escape,
}

/// Side effects returned by [`DatePickerState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DatePickerEffect {
    /// Move keyboard focus to the grid cell for this date.
    FocusDate(DateValue),
    /// The user selected a valid, enabled date (single-date mode).
    Selected(DateValue),
    /// The user's first pick in range mode anchored `start` (picker stays open for the second pick).
    RangeAnchor(DateValue),
    /// The user's second pick in range mode committed a normalized [`DateRange`].
    RangeSelected(DateRange),
    /// `Escape` cancelled an in-progress range anchor (picker stays open).
    RangeCancelled,
    /// The user pressed Escape to dismiss the picker.
    Dismiss,
}

/// State for a standalone [`DatePicker`](super::DatePicker) month calendar (supporting both
/// single-date and inclusive two-pick range selection).
#[derive(Clone, Debug)]
pub struct DatePickerState {
    pub(crate) id: u64,
    view: CalendarMonth,
    selected: Option<DateValue>,
    phase: DatePickerPhase,
    selection_mode: DateSelectionMode,
    range: CalendarRangeState,
}

/// Compares observable calendar state (`view`, `selected`, `phase`, `selection_mode`, and
/// `range`), ignoring the private per-instance default-key `id`.
impl PartialEq for DatePickerState {
    fn eq(&self, other: &Self) -> bool {
        self.view == other.view
            && self.selected == other.selected
            && self.phase == other.phase
            && self.selection_mode == other.selection_mode
            && self.range == other.range
    }
}

impl Eq for DatePickerState {}

impl Default for DatePickerState {
    fn default() -> Self {
        DatePickerState::new(None)
    }
}

impl DatePickerState {
    /// Creates a single-date picker initialized with `selected`. When `Some(d)`, the displayed
    /// month and roving focus start on `d`; when `None`, they start on `2026-01-01` (use
    /// [`Self::for_month`] or [`Self::with_focus`] to open on a specific month/day).
    pub fn new(selected: Option<DateValue>) -> DatePickerState {
        let anchor = selected.unwrap_or(DEFAULT_ANCHOR_DATE);
        DatePickerState::with_focus(selected, anchor)
    }

    /// Creates an unselected single-date picker displaying `year`/`month` (clamped to valid civil
    /// bounds).
    pub fn for_month(year: i32, month: u8) -> DatePickerState {
        let y = clamp_year(year);
        let m = month.clamp(1, 12);
        let anchor = DateValue::new(y, m, 1).unwrap_or(DEFAULT_ANCHOR_DATE);
        DatePickerState::with_focus(None, anchor)
    }

    /// Creates a single-date picker with `selected` and roving focus starting at `focused`.
    pub fn with_focus(selected: Option<DateValue>, focused: DateValue) -> DatePickerState {
        DatePickerState {
            id: next_field_id(),
            view: CalendarMonth::from_date(focused),
            selected,
            phase: DatePickerPhase::Idle { focused },
            selection_mode: DateSelectionMode::Single,
            range: CalendarRangeState::default(),
        }
    }

    /// Creates a range-selection picker initialized with `selected` (normalized so `start <= end`).
    /// When `Some(r)`, the displayed month and roving focus start on `r.start`; when `None`, they
    /// start on `2026-01-01` (use [`Self::for_month_range`] or [`Self::with_range_focus`] to open
    /// on a specific month/day).
    pub fn new_range(selected: Option<DateRange>) -> DatePickerState {
        let normalized = selected.map(DateRange::normalized);
        let anchor = normalized.map_or(DEFAULT_ANCHOR_DATE, |r| r.start);
        DatePickerState::with_range_focus(normalized, anchor)
    }

    /// Creates an unselected range-selection picker displaying `year`/`month` (clamped to valid
    /// civil bounds).
    pub fn for_month_range(year: i32, month: u8) -> DatePickerState {
        let y = clamp_year(year);
        let m = month.clamp(1, 12);
        let anchor = DateValue::new(y, m, 1).unwrap_or(DEFAULT_ANCHOR_DATE);
        DatePickerState::with_range_focus(None, anchor)
    }

    /// Creates a range-selection picker with `selected` (normalized) and roving focus at `focused`.
    pub fn with_range_focus(selected: Option<DateRange>, focused: DateValue) -> DatePickerState {
        DatePickerState {
            id: next_field_id(),
            view: CalendarMonth::from_date(focused),
            selected: None,
            phase: DatePickerPhase::Idle { focused },
            selection_mode: DateSelectionMode::Range,
            range: CalendarRangeState::new(selected),
        }
    }

    /// Unique per-instance identifier used to build default calendar keys (`"date-picker-{id}"`).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Active selection mode (`Single` or `Range`).
    pub fn selection_mode(&self) -> DateSelectionMode {
        self.selection_mode
    }

    /// Whether this picker is in two-pick range selection mode.
    pub fn is_range_mode(&self) -> bool {
        self.selection_mode == DateSelectionMode::Range
    }

    /// Switches between single-date and range selection mode, clearing any pending range anchor
    /// or hover preview when switching to [`DateSelectionMode::Single`].
    pub fn set_selection_mode(&mut self, mode: DateSelectionMode) {
        self.selection_mode = mode;
        if mode == DateSelectionMode::Single {
            self.range.clear_anchor();
            self.range.clear_preview();
        }
    }

    /// The currently selected single date, if any.
    pub fn selected(&self) -> Option<DateValue> {
        self.selected
    }

    /// Reference to the underlying [`CalendarRangeState`] (committed range, pending anchor, and
    /// live preview state).
    pub fn range_state(&self) -> &CalendarRangeState {
        &self.range
    }

    /// The last committed inclusive [`DateRange`], if any.
    pub fn selected_range(&self) -> Option<DateRange> {
        self.range.selected()
    }

    /// First-pick anchor date while awaiting the second pick in range mode, if any.
    pub fn range_anchor(&self) -> Option<DateValue> {
        self.range.anchor()
    }

    /// Live candidate [`DateRange`] previewed between the first-pick anchor and the currently
    /// hovered/focused day, or `None` when not in the middle of a range pick.
    pub fn preview_range(&self) -> Option<DateRange> {
        self.range.preview_range()
    }

    /// Active [`DateRange`] highlighted by the calendar: [`Self::preview_range`] while picking,
    /// otherwise [`Self::selected_range`].
    pub fn active_range(&self) -> Option<DateRange> {
        self.range.active_range()
    }

    /// The currently displayed (leading) calendar month.
    pub fn view_month(&self) -> CalendarMonth {
        self.view
    }

    /// Consecutive calendar months visible starting at [`Self::view_month`] when rendering `count`
    /// months side by side (clamped to `1..=12` and stopping at `9999-12`).
    pub fn visible_months(&self, count: usize) -> Vec<CalendarMonth> {
        let count = count.clamp(1, 12);
        let mut out = Vec::with_capacity(count);
        for offset in 0..count {
            if let Some(m) = self.view.add_months(offset as i32) {
                out.push(m);
            } else {
                break;
            }
        }
        out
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

    /// Programmatically sets the selected single date, syncing the displayed month and focused day
    /// when `Some(d)`.
    pub fn set_selected(&mut self, date: Option<DateValue>) {
        self.selected = date;
        if let Some(d) = date {
            self.view = CalendarMonth::from_date(d);
            self.set_focused_date(d);
        }
    }

    /// Programmatically sets the committed [`DateRange`] (normalized so `start <= end`), clearing
    /// any pending anchor and syncing the displayed month and focused day to `start` when `Some`.
    pub fn set_selected_range(&mut self, range: Option<DateRange>) {
        let normalized = range.map(DateRange::normalized);
        self.range.set_selected(normalized);
        if let Some(r) = normalized {
            self.view = CalendarMonth::from_date(r.start);
            self.set_focused_date(r.start);
        }
    }

    /// Cancels any in-progress range anchor and transient hover/focus preview (keeping any
    /// previously committed range intact).
    pub fn clear_range_anchor(&mut self) {
        self.range.clear_anchor();
    }

    /// Clears transient hover and keyboard range-preview endpoints without changing the committed
    /// range or pending anchor.
    pub fn clear_preview(&mut self) {
        self.range.clear_preview();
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

    fn sync_view_for_date(&mut self, date: DateValue, visible_months: usize) {
        let target = CalendarMonth::from_date(date);
        if visible_months <= 1 {
            self.view = target;
            return;
        }
        let span = (visible_months - 1) as i32;
        let last = self
            .view
            .add_months(span)
            .unwrap_or(CalendarMonth::from_date(MAX_CIVIL_DATE));
        if target < self.view {
            self.view = target;
        } else if target > last {
            self.view = target
                .add_months(-span)
                .unwrap_or(CalendarMonth::from_date(MIN_CIVIL_DATE));
        }
    }

    fn update_keyboard_preview(&mut self, target: DateValue, constraints: &DateConstraints) {
        if self.selection_mode == DateSelectionMode::Range
            && let Some(anchor) = self.range.anchor()
        {
            let valid = constraints.is_valid_range_end(anchor, target).then_some(target);
            self.range.set_preview_focus(valid);
        }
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
        self.step_with_options(event, first_day_of_week, constraints, 1)
    }

    pub(crate) fn step_with_options(
        &mut self,
        event: DatePickerEvent,
        first_day_of_week: Weekday,
        constraints: &DateConstraints,
        visible_months: usize,
    ) -> Effects<DatePickerEffect> {
        let visible_months = visible_months.clamp(1, 12);
        match event {
            DatePickerEvent::CellFocused(date) => {
                self.sync_view_for_date(date, visible_months);
                self.phase = DatePickerPhase::Focused { focused: date };
                self.update_keyboard_preview(date, constraints);
                Effects::none()
            }
            DatePickerEvent::CellBlurred(date) => {
                if self.phase == (DatePickerPhase::Focused { focused: date }) {
                    self.phase = DatePickerPhase::Idle { focused: date };
                }
                Effects::none()
            }
            DatePickerEvent::CellHovered(date) => {
                if self.selection_mode == DateSelectionMode::Range {
                    let valid = match self.range.anchor() {
                        Some(anchor) => constraints.is_valid_range_end(anchor, date),
                        None => !constraints.is_disabled(date),
                    };
                    self.range.set_hovered(valid.then_some(date));
                }
                Effects::none()
            }
            DatePickerEvent::CellUnhovered(date) => {
                if self.selection_mode == DateSelectionMode::Range {
                    self.range.clear_hovered(date);
                }
                Effects::none()
            }
            DatePickerEvent::MoveDays(days) => {
                let raw = self
                    .focused()
                    .add_days(days)
                    .unwrap_or(if days < 0 { MIN_CIVIL_DATE } else { MAX_CIVIL_DATE });
                let target = constraints.clamp(raw);
                self.sync_view_for_date(target, visible_months);
                self.phase = DatePickerPhase::Focused { focused: target };
                self.update_keyboard_preview(target, constraints);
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
                if focus_cell {
                    self.sync_view_for_date(target, visible_months);
                    self.phase = DatePickerPhase::Focused { focused: target };
                    self.update_keyboard_preview(target, constraints);
                    Effects::one(DatePickerEffect::FocusDate(target))
                } else {
                    self.view = CalendarMonth::from_date(target);
                    self.set_focused_date(target);
                    if self.selection_mode == DateSelectionMode::Range {
                        self.range.set_hovered(None);
                    }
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
                if focus_cell {
                    self.sync_view_for_date(target, visible_months);
                    self.phase = DatePickerPhase::Focused { focused: target };
                    self.update_keyboard_preview(target, constraints);
                    Effects::one(DatePickerEffect::FocusDate(target))
                } else {
                    self.view = CalendarMonth::from_date(target);
                    self.set_focused_date(target);
                    if self.selection_mode == DateSelectionMode::Range {
                        self.range.set_hovered(None);
                    }
                    Effects::none()
                }
            }
            DatePickerEvent::StartOfWeek => {
                let target = constraints.clamp(start_of_week(self.focused(), first_day_of_week));
                self.sync_view_for_date(target, visible_months);
                self.phase = DatePickerPhase::Focused { focused: target };
                self.update_keyboard_preview(target, constraints);
                Effects::one(DatePickerEffect::FocusDate(target))
            }
            DatePickerEvent::EndOfWeek => {
                let target = constraints.clamp(end_of_week(self.focused(), first_day_of_week));
                self.sync_view_for_date(target, visible_months);
                self.phase = DatePickerPhase::Focused { focused: target };
                self.update_keyboard_preview(target, constraints);
                Effects::one(DatePickerEffect::FocusDate(target))
            }
            DatePickerEvent::Select(date) => {
                if constraints.is_disabled(date) {
                    return Effects::none();
                }
                self.sync_view_for_date(date, visible_months);
                self.phase = DatePickerPhase::Focused { focused: date };
                match self.selection_mode {
                    DateSelectionMode::Single => {
                        self.selected = Some(date);
                        Effects::one(DatePickerEffect::Selected(date))
                    }
                    DateSelectionMode::Range => {
                        if let Some(anchor) = self.range.anchor() {
                            if constraints.is_disabled(anchor) {
                                self.range.clear_anchor();
                            } else if !constraints.is_valid_range_end(anchor, date) {
                                return Effects::none();
                            }
                        }
                        match self.range.pick(date) {
                            None => Effects::one(DatePickerEffect::RangeAnchor(date)),
                            Some(range) => Effects::one(DatePickerEffect::RangeSelected(range)),
                        }
                    }
                }
            }
            DatePickerEvent::Escape => {
                if self.selection_mode == DateSelectionMode::Range && self.range.cancel_anchor() {
                    Effects::one(DatePickerEffect::RangeCancelled)
                } else {
                    Effects::one(DatePickerEffect::Dismiss)
                }
            }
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
