//! Calendar date picker ([`DatePicker`]) and segmented date field with calendar popover
//! ([`DateField`]).
//!
//! [`DatePicker`] renders a proleptic Gregorian month grid (`role="grid"` with
//! `role="columnheader"` weekdays and `role="gridcell"` days) with previous/next month and year
//! navigation, keyboard arrow / `PageUp` / `PageDown` / `Home` / `End` / `Enter` / `Space` /
//! `Escape` handling, `today` indicator (`aria-current="date"`), selected state, `min`/`max`
//! bounds, custom disabled-date predicates, and configurable first day of week.
//!
//! [`DateField`] pairs segmented Year/Month/Day keyboard entry (matching [`crate::TimeField`]
//! and [`crate::DateTimeField`]) with a trailing calendar button that opens [`DatePicker`] in a
//! [`crate::Popover`].

mod calendar;
mod field;
mod field_state;
mod state;
mod wiring;

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{Current, Direction, El, Icon, Key, KeyEvent, LiveRegion, Tx, col, el, icon, row, text};

pub(crate) use self::calendar::{DateConstraints, DisabledDateFn, day_key};
pub use self::calendar::{CalendarDay, CalendarMonth, MonthGrid};
pub use self::field::DateField;
pub use self::field_state::DateFieldState;
pub use self::state::{
    DatePickerEffect, DatePickerEvent, DatePickerPhase, DatePickerState, DatePopoverPhase,
};
use crate::controls::time_field::bind::{
    Bind, Erased, OptLensFn, SelectFn, TxFn, erase_opt_lens, state, typed,
};
use crate::{DateValue, Kit, State, Weekday, glyphs};

const CELL_W: f32 = 32.0;
const CELL_H: f32 = 28.0;
const CELL_GAP: f32 = 2.0;
const GRID_W: f32 = CELL_W * 7.0 + CELL_GAP * 6.0;

/// Everything one segmented field hands its embedded calendar: the values, bounds, wiring and
/// callbacks that describe the popover it fills.
pub(crate) struct DatePickerEmbed {
    pub(crate) key: String,
    pub(crate) label: Option<String>,
    pub(crate) today: Option<DateValue>,
    pub(crate) min: Option<DateValue>,
    pub(crate) max: Option<DateValue>,
    pub(crate) first_day_of_week: Weekday,
    pub(crate) is_disabled: Option<DisabledDateFn>,
    pub(crate) bind: Option<Rc<dyn Bind>>,
    pub(crate) lens: Option<OptLensFn<DatePickerState>>,
    pub(crate) on_select: Option<SelectFn<DateValue>>,
    pub(crate) on_escape: Option<TxFn>,
}

/// Standalone month-grid calendar widget (`role="grid"` with `role="gridcell"` day cells).
///
/// Embed directly in a panel or open inside a [`crate::Popover`] (as [`DateField`] and
/// [`crate::DateTimeField`] do). Supports mouse selection and full keyboard navigation:
/// `Left`/`Right` move by day, `Up`/`Down` by week, `PageUp`/`PageDown` by month,
/// `Shift+PageUp`/`Shift+PageDown` by year, `Home`/`End` to start/end of week, `Enter`/`Space`
/// to select, and `Escape` to dismiss.
///
/// ```
/// # use rune_kit::{DatePicker, DatePickerState, DateValue, Kit};
/// struct App { picker: DatePickerState }
/// # let s = App { picker: DatePickerState::new(DateValue::new(2026, 4, 15)) };
/// # let k = &Kit::neutral(true);
/// let el = DatePicker::new(&s.picker)
///     .on_edit(|s: &mut App| &mut s.picker)
///     .on_select(|_s: &mut App, _date| {})
///     .build(k);
/// # let _ = el;
/// ```
pub struct DatePicker {
    state: DatePickerState,
    key: Option<String>,
    label: Option<String>,
    today: Option<DateValue>,
    min: Option<DateValue>,
    max: Option<DateValue>,
    first_day_of_week: Weekday,
    is_disabled: Option<DisabledDateFn>,
    visual_state: State,
    lens: Option<OptLensFn<DatePickerState>>,
    on_select: Option<SelectFn<DateValue>>,
    on_escape: Option<TxFn>,
    bind: Option<Rc<dyn Bind>>,
}

impl DatePicker {
    /// Creates a month calendar displaying `state`.
    pub fn new(state: &DatePickerState) -> DatePicker {
        DatePicker {
            state: state.clone(),
            key: None,
            label: None,
            today: None,
            min: None,
            max: None,
            first_day_of_week: Weekday::Sunday,
            is_disabled: None,
            visual_state: State::Rest,
            lens: None,
            on_select: None,
            on_escape: None,
            bind: None,
        }
    }

    /// Internal constructor used by [`DateField`] and [`crate::DateTimeField`] to embed a
    /// calendar inside their popover without re-monomorphizing on application state `S`.
    pub(crate) fn with_erased(state: &DatePickerState, embed: DatePickerEmbed) -> DatePicker {
        DatePicker {
            state: state.clone(),
            key: Some(embed.key),
            label: embed.label,
            today: embed.today,
            min: embed.min,
            max: embed.max,
            first_day_of_week: embed.first_day_of_week,
            is_disabled: embed.is_disabled,
            visual_state: State::Rest,
            lens: embed.lens,
            on_select: embed.on_select,
            on_escape: embed.on_escape,
            bind: embed.bind,
        }
    }

    /// Sets an explicit key prefix for this calendar and its controls (`"{key}-prev-year"`,
    /// `"{key}-prev-month"`, `"{key}-heading"`, `"{key}-next-month"`, `"{key}-next-year"`,
    /// `"{key}-grid"`, and `"{key}-day-YYYY-MM-DD"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Accessible name for the calendar grid (defaults to `"Calendar"`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Highlights `date` as today and marks its cell with `aria-current="date"`.
    pub fn today(mut self, date: DateValue) -> Self {
        self.today = Some(date);
        self
    }

    /// Sets the inclusive minimum selectable date.
    pub fn min(mut self, min: DateValue) -> Self {
        self.min = Some(min);
        self
    }

    /// Sets the inclusive maximum selectable date.
    pub fn max(mut self, max: DateValue) -> Self {
        self.max = Some(max);
        self
    }

    /// Sets both inclusive minimum and maximum selectable dates.
    pub fn range(mut self, range: RangeInclusive<DateValue>) -> Self {
        self.min = Some(*range.start());
        self.max = Some(*range.end());
        self
    }

    /// Sets the first column weekday (default [`Weekday::Sunday`]).
    pub fn first_day_of_week(mut self, day: Weekday) -> Self {
        self.first_day_of_week = day;
        self
    }

    /// Marks dates matching `f` as disabled (non-selectable, dimmed, `aria-disabled="true"`).
    pub fn is_disabled(mut self, f: impl Fn(DateValue) -> bool + 'static) -> Self {
        self.is_disabled = Some(Rc::new(f));
        self
    }

    crate::controls::state_setters!(
        visual_state;
        /// Forces a visual state for galleries and stories (`State::Rest` uses live interaction).
        ;
        /// Disables the entire calendar, dimming it and stripping all interaction handlers.
    );

    /// Binds this calendar to its [`DatePickerState`] in the application state.
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut DatePickerState + 'static,
    ) -> Self {
        self.lens = Some(erase_opt_lens::<S, DatePickerState>(move |s| Some(f(s))));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called when the user selects an enabled date via click, `Enter`, or `Space`.
    pub fn on_select<S: 'static>(self, f: impl Fn(&mut S, DateValue) + 'static) -> Self {
        self.on_select_tx(move |s: &mut S, d, _| f(s, d))
    }

    /// [`Self::on_select`] with access to [`Tx`].
    pub fn on_select_tx<S: 'static>(mut self, f: impl Fn(&mut S, DateValue, &mut Tx) + 'static) -> Self {
        self.on_select = Some(Rc::new(move |s: &mut Erased, d, tx: &mut Tx| f(state::<S>(s), d, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called when the user presses `Escape` while a calendar cell has focus.
    pub fn on_escape<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_escape = Some(Rc::new(move |s: &mut Erased, tx: &mut Tx| f(state::<S>(s), tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Builds the calendar element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let disabled = self.visual_state == State::Disabled;
        let constraints = DateConstraints::normalized(self.min, self.max, self.is_disabled);
        let prefix = self.key.clone().unwrap_or_else(|| format!("date-picker-{}", self.state.id));
        let month = self.state.view_month();
        let grid = MonthGrid::build(month, self.first_day_of_week);
        let roving = if grid.contains(self.state.focused()) {
            self.state.focused()
        } else {
            month.first_day()
        };

        let wire = (!disabled)
            .then(|| {
                let bind = self.bind.as_ref()?;
                let lens = self.lens.as_ref()?;
                Some(PickerWiring {
                    bind: Rc::clone(bind),
                    lens: Rc::clone(lens),
                    on_select: self.on_select.clone(),
                    on_escape: self.on_escape.clone(),
                    first_day_of_week: self.first_day_of_week,
                    constraints: constraints.clone(),
                    prefix: Rc::from(prefix.as_str()),
                })
            })
            .flatten();

        let header = build_header(k, &prefix, month, &constraints, disabled, wire.as_ref());
        let grid_label = self
            .label
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| format!("Calendar, {}", month.title()));

        let mut weekday_row = row().key(format!("{prefix}-weekdays")).role("row").row_index(1).gap(CELL_GAP);
        for (col_idx, wd) in grid.weekdays.into_iter().enumerate() {
            weekday_row = weekday_row.child(
                row()
                    .key(format!("{prefix}-wd-{col_idx}"))
                    .role("columnheader")
                    .label(wd.full_name())
                    .row_index(1)
                    .column_index(col_idx + 1)
                    .size(CELL_W, 22.0)
                    .center()
                    .child(text(wd.short_name()).font(k.ty.small_medium).color(k.c.text_muted).unselectable().a11y_hidden()),
            );
        }

        let mut grid_col = col()
            .key(format!("{prefix}-grid"))
            .role("grid")
            .label(grid_label)
            .row_count(7)
            .column_count(7)
            .gap(CELL_GAP)
            .child(weekday_row);

        for (week_idx, week) in grid.weeks.into_iter().enumerate() {
            let a11y_row = week_idx + 2;
            let mut week_row = row()
                .key(format!("{prefix}-week-{week_idx}"))
                .role("row")
                .row_index(a11y_row)
                .gap(CELL_GAP);
            for (col_idx, cell) in week.into_iter().enumerate() {
                let Some(day) = cell else {
                    week_row = week_row.child(el().size(CELL_W, CELL_H).a11y_hidden());
                    continue;
                };
                let is_selected = self.state.selected() == Some(day.date);
                let is_today = self.today == Some(day.date);
                let day_disabled = constraints.is_disabled(day.date);
                let is_roving = day.date == roving;
                let mut cell_el = build_day_cell(
                    k,
                    &prefix,
                    day,
                    a11y_row,
                    col_idx + 1,
                    is_selected,
                    is_today,
                    day_disabled,
                    disabled,
                    is_roving,
                );
                if let Some(w) = &wire {
                    cell_el = w.bind_day(cell_el, day.date, day_disabled);
                }
                week_row = week_row.child(cell_el);
            }
            grid_col = grid_col.child(week_row);
        }

        let mut root = col()
            .key(prefix)
            .w(GRID_W)
            .gap(6.0)
            .disabled(disabled)
            .child(header)
            .child(grid_col);
        if disabled {
            root = root.opacity(0.5);
        }
        root
    }
}

fn build_header(
    k: &Kit,
    prefix: &str,
    month: CalendarMonth,
    constraints: &DateConstraints,
    disabled: bool,
    wire: Option<&PickerWiring>,
) -> El {
    let nav_btn = |suffix: &str, glyph: &'static Icon, label: &'static str, enabled: bool, ev: DatePickerEvent| {
        let active = enabled && !disabled;
        let color = if active { k.c.icon_muted } else { k.c.icon_faint };
        let mut btn = row()
            .key(format!("{prefix}-{suffix}"))
            .role("button")
            .label(label)
            .size(24.0, 24.0)
            .center()
            .radius(k.radius.sm)
            .disabled(!active)
            .child(icon(glyph, 14.0).color(color));
        if active {
            btn = k.interactive(btn.focusable(true).hit());
            if let Some(w) = wire {
                btn = w.bind_nav(btn, ev);
            }
        } else {
            btn = btn.opacity(0.45);
        }
        btn
    };

    let prev_year = nav_btn(
        "prev-year",
        &glyphs::CHEVRONS_LEFT,
        "Previous year",
        constraints.can_go_prev_year(month),
        DatePickerEvent::MoveYears { delta: -1, focus_cell: false },
    );
    let prev_month = nav_btn(
        "prev-month",
        &glyphs::CHEVRON_LEFT,
        "Previous month",
        constraints.can_go_prev_month(month),
        DatePickerEvent::MoveMonths { delta: -1, focus_cell: false },
    );
    let next_month = nav_btn(
        "next-month",
        &glyphs::CHEVRON_RIGHT,
        "Next month",
        constraints.can_go_next_month(month),
        DatePickerEvent::MoveMonths { delta: 1, focus_cell: false },
    );
    let next_year = nav_btn(
        "next-year",
        &glyphs::CHEVRONS_RIGHT,
        "Next year",
        constraints.can_go_next_year(month),
        DatePickerEvent::MoveYears { delta: 1, focus_cell: false },
    );

    let heading = row()
        .key(format!("{prefix}-heading"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .center()
        .live_region(LiveRegion::Polite)
        .child(text(month.title()).font(k.ty.ui_medium).color(k.c.text_strong).unselectable());

    row()
        .key(format!("{prefix}-header"))
        .w_full()
        .center_y()
        .gap(2.0)
        .child(prev_year)
        .child(prev_month)
        .child(heading)
        .child(next_month)
        .child(next_year)
}

#[allow(clippy::too_many_arguments)]
fn build_day_cell(
    k: &Kit,
    prefix: &str,
    day: CalendarDay,
    a11y_row: usize,
    a11y_col: usize,
    is_selected: bool,
    is_today: bool,
    day_disabled: bool,
    widget_disabled: bool,
    is_roving: bool,
) -> El {
    let c = &k.c;
    let mut cell = row()
        .key(day_key(prefix, day.date))
        .role("gridcell")
        .label(day.date.full_label())
        .row_index(a11y_row)
        .column_index(a11y_col)
        .focus_selected(is_selected)
        .size(CELL_W, CELL_H)
        .center()
        .radius(k.radius.sm);

    if is_today {
        cell = cell.current(Current::Date);
    }

    let (fg, font) = if is_selected && !day_disabled {
        cell = cell.fill(c.bg_contrast);
        if !widget_disabled {
            cell = cell
                .hover(k.on(c.contrast_hover, c.bg_contrast))
                .press(k.on(c.contrast_pressed, c.bg_contrast));
        }
        (c.text_contrast, k.ty.ui_medium)
    } else if day_disabled {
        cell = cell.opacity(0.45);
        (c.text_faint, k.ty.ui_compact)
    } else if is_today {
        cell = cell.border(1.0, c.border_focus);
        if !widget_disabled {
            cell = cell.hover(c.hover).press(c.pressed);
        }
        (c.text_strong, k.ty.ui_medium)
    } else if !day.in_month {
        if !widget_disabled {
            cell = cell.hover(c.hover).press(c.pressed);
        }
        (c.text_faint, k.ty.ui_compact)
    } else {
        if !widget_disabled {
            cell = cell.hover(c.hover).press(c.pressed);
        }
        (c.text_base, k.ty.ui_compact)
    };

    if widget_disabled {
        cell = cell.disabled(true);
    } else {
        cell = cell
            .focusable(true)
            .tab_index(if is_roving { 0 } else { -1 })
            .focus_ring(2.0, 1.0, c.border_focus);
        if day_disabled {
            cell = cell.aria_disabled(true);
        } else {
            cell = cell.hit();
        }
    }

    cell.child(text(format!("{}", day.date.day())).font(font).color(fg).unselectable().a11y_hidden())
}

struct PickerWiring {
    bind: Rc<dyn Bind>,
    lens: OptLensFn<DatePickerState>,
    on_select: Option<SelectFn<DateValue>>,
    on_escape: Option<TxFn>,
    first_day_of_week: Weekday,
    constraints: DateConstraints,
    prefix: Rc<str>,
}

impl PickerWiring {
    fn dispatch(&self, s: &mut Erased, tx: &mut Tx, event: DatePickerEvent) {
        let Some(st) = (self.lens)(s) else {
            return;
        };
        let effects = st.step_with_constraints(event, self.first_day_of_week, &self.constraints);
        for eff in effects {
            match eff {
                DatePickerEffect::FocusDate(d) => tx.focus(day_key(&self.prefix, d), true),
                DatePickerEffect::Selected(d) => {
                    if let Some(cb) = &self.on_select {
                        cb(s, d, tx);
                    }
                }
                DatePickerEffect::Dismiss => {
                    if let Some(cb) = &self.on_escape {
                        cb(s, tx);
                    }
                }
            }
        }
    }

    fn bind_nav(&self, e: El, event: DatePickerEvent) -> El {
        let w = self.clone_wire();
        self.bind.press(e, Rc::new(move |s: &mut Erased, tx: &mut Tx| w.dispatch(s, tx, event)))
    }

    fn bind_day(&self, mut e: El, date: DateValue, day_disabled: bool) -> El {
        let w_focus = self.clone_wire();
        e = self.bind.focus_change(
            e,
            Rc::new(move |s: &mut Erased, focused: bool, tx: &mut Tx| {
                let ev = if focused {
                    DatePickerEvent::CellFocused(date)
                } else {
                    DatePickerEvent::CellBlurred(date)
                };
                w_focus.dispatch(s, tx, ev);
            }),
        );

        let w_key = self.clone_wire();
        e = self.bind.key(
            e,
            Rc::new(move |s: &mut Erased, ev: &KeyEvent, tx: &mut Tx| {
                handle_picker_key(&w_key, s, ev, tx, date)
            }),
        );

        if !day_disabled {
            let w_press = self.clone_wire();
            e = self.bind.press(
                e,
                Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                    w_press.dispatch(s, tx, DatePickerEvent::Select(date));
                }),
            );
        }
        e
    }

    fn clone_wire(&self) -> PickerWiring {
        PickerWiring {
            bind: Rc::clone(&self.bind),
            lens: Rc::clone(&self.lens),
            on_select: self.on_select.clone(),
            on_escape: self.on_escape.clone(),
            first_day_of_week: self.first_day_of_week,
            constraints: self.constraints.clone(),
            prefix: Rc::clone(&self.prefix),
        }
    }
}

fn handle_picker_key(
    w: &PickerWiring,
    s: &mut Erased,
    ev: &KeyEvent,
    tx: &mut Tx,
    cell_date: DateValue,
) -> bool {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo {
        return false;
    }
    let rtl = tx.key_direction() == Direction::Rtl;
    let event = match &ev.key {
        Key::Left => DatePickerEvent::MoveDays(if rtl { 1 } else { -1 }),
        Key::Right => DatePickerEvent::MoveDays(if rtl { -1 } else { 1 }),
        Key::Up => DatePickerEvent::MoveDays(-7),
        Key::Down => DatePickerEvent::MoveDays(7),
        Key::PageUp => {
            if ev.mods.shift {
                DatePickerEvent::MoveYears { delta: -1, focus_cell: true }
            } else {
                DatePickerEvent::MoveMonths { delta: -1, focus_cell: true }
            }
        }
        Key::PageDown => {
            if ev.mods.shift {
                DatePickerEvent::MoveYears { delta: 1, focus_cell: true }
            } else {
                DatePickerEvent::MoveMonths { delta: 1, focus_cell: true }
            }
        }
        Key::Home => DatePickerEvent::StartOfWeek,
        Key::End => DatePickerEvent::EndOfWeek,
        Key::Enter => DatePickerEvent::Select(cell_date),
        Key::Text(txt) if txt == " " => DatePickerEvent::Select(cell_date),
        Key::Escape => DatePickerEvent::Escape,
        _ => return false,
    };
    w.dispatch(s, tx, event);
    true
}

#[cfg(test)]
#[path = "picker_tests.rs"]
mod tests;
