//! Calendar date picker ([`DatePicker`]) and segmented date field with calendar popover
//! ([`DateField`]), backed by [`rune_headless::DatePicker`] and [`rune_headless::DateField`] as
//! the single source of truth for grid geometry, keyboard navigation, and WAI-ARIA wiring.

mod field;

use std::ops::RangeInclusive;

use rune::{El, Icon, Tx, col, el, icon, row, text};
use rune_headless::CalendarNavAction;

pub use self::field::DateField;
pub use rune_headless::{
    CalendarDay, CalendarMonth, DateFieldState, DatePickerEffect, DatePickerEvent, DatePickerPhase,
    DatePickerState, DatePopoverPhase, MonthGrid,
};
use crate::{DateValue, Kit, State, Weekday, glyphs};

const CELL_W: f32 = 32.0;
const CELL_H: f32 = 28.0;
const CELL_GAP: f32 = 2.0;
const DAY_LABELS: [&str; 32] = [
    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15",
    "16", "17", "18", "19", "20", "21", "22", "23", "24", "25", "26", "27", "28", "29", "30", "31",
];

fn grid_w(k: &Kit) -> f32 {
    k.text_size(CELL_W) * 7.0 + CELL_GAP * 6.0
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
/// # use rune_kit_core::{DatePicker, DatePickerState, DateValue, Kit};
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
    inner: rune_headless::DatePicker,
    visual_state: State,
}

impl DatePicker {
    /// Creates a month calendar displaying `state`.
    pub fn new(state: &DatePickerState) -> DatePicker {
        DatePicker { inner: rune_headless::DatePicker::new(state), visual_state: State::Rest }
    }

    /// Wraps a pre-wired [`rune_headless::DatePicker`] (used by [`DateField`] and
    /// [`crate::DateTimeField`] to style their embedded popover calendar).
    pub(crate) fn from_headless(inner: rune_headless::DatePicker) -> DatePicker {
        DatePicker { inner, visual_state: State::Rest }
    }

    /// Sets an explicit key prefix for this calendar and its controls (`"{key}-prev-year"`,
    /// `"{key}-prev-month"`, `"{key}-heading"`, `"{key}-next-month"`, `"{key}-next-year"`,
    /// `"{key}-grid"`, and `"{key}-day-YYYY-MM-DD"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.inner = self.inner.key(key);
        self
    }

    /// Accessible name for the calendar grid (defaults to `"Calendar, <Month YYYY>"`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.inner = self.inner.label(label);
        self
    }

    /// Highlights `date` as today and marks its cell with `aria-current="date"`.
    pub fn today(mut self, date: DateValue) -> Self {
        self.inner = self.inner.today(date);
        self
    }

    /// Sets the inclusive minimum selectable date.
    pub fn min(mut self, min: DateValue) -> Self {
        self.inner = self.inner.min(min);
        self
    }

    /// Sets the inclusive maximum selectable date.
    pub fn max(mut self, max: DateValue) -> Self {
        self.inner = self.inner.max(max);
        self
    }

    /// Sets both inclusive minimum and maximum selectable dates.
    pub fn range(mut self, range: RangeInclusive<DateValue>) -> Self {
        self.inner = self.inner.range(range);
        self
    }

    /// Sets the first column weekday (default [`Weekday::Sunday`]).
    pub fn first_day_of_week(mut self, day: Weekday) -> Self {
        self.inner = self.inner.first_day_of_week(day);
        self
    }

    /// Marks dates matching `f` as disabled (non-selectable, dimmed, `aria-disabled="true"`).
    pub fn is_disabled(mut self, f: impl Fn(DateValue) -> bool + 'static) -> Self {
        self.inner = self.inner.is_disabled(f);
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
        self.inner = self.inner.on_edit(f);
        self
    }

    /// Called when the user selects an enabled date via click, `Enter`, or `Space`.
    pub fn on_select<S: 'static>(mut self, f: impl Fn(&mut S, DateValue) + 'static) -> Self {
        self.inner = self.inner.on_select(f);
        self
    }

    /// [`Self::on_select`] with access to [`Tx`].
    pub fn on_select_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, DateValue, &mut Tx) + 'static,
    ) -> Self {
        self.inner = self.inner.on_select_tx(f);
        self
    }

    /// Called when the user presses `Escape` while a calendar cell has focus.
    pub fn on_escape<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.inner = self.inner.on_escape(f);
        self
    }

    /// Builds the calendar element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let disabled = self.visual_state == State::Disabled;
        let kit_nav = k.clone();
        let heading_font = k.ty.ui_medium;
        let heading_color = k.c.text_strong;
        let wd_font = k.ty.small_medium;
        let wd_color = k.c.text_muted;
        let kit_day = k.clone();

        let mut root_container = col().w(grid_w(k)).gap(6.0);
        if disabled {
            root_container = root_container.opacity(0.5);
        }

        self.inner
            .disabled(disabled)
            .root_container(root_container)
            .header_container(row().w_full().center_y().gap(2.0))
            .grid_container(col().gap(CELL_GAP))
            .weekdays_row(row().gap(CELL_GAP))
            .render_week_row(|_| row().gap(CELL_GAP))
            .render_empty_cell({
                let (cw, ch) = (k.text_size(CELL_W), k.text_size(CELL_H));
                move || el().size(cw, ch)
            })
            .render_nav(move |nav| {
                let glyph: &'static Icon = match nav.action {
                    CalendarNavAction::PrevYear => &glyphs::CHEVRONS_LEFT,
                    CalendarNavAction::PrevMonth => &glyphs::CHEVRON_LEFT,
                    CalendarNavAction::NextMonth => &glyphs::CHEVRON_RIGHT,
                    CalendarNavAction::NextYear => &glyphs::CHEVRONS_RIGHT,
                };
                let color = if nav.active { kit_nav.c.icon_muted } else { kit_nav.c.icon_faint };
                let btn = row()
                    .size(kit_nav.text_size(24.0), kit_nav.text_size(24.0))
                    .center()
                    .radius(kit_nav.radius.sm)
                    .child(icon(glyph, kit_nav.text_size(14.0)).color(color));
                if nav.active { kit_nav.interactive(btn) } else { btn.opacity(0.45) }
            })
            .render_heading(move |month| {
                row()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .center()
                    .child(text(month.title()).font(heading_font).color(heading_color).unselectable())
            })
            .render_weekday({
                let (cw, wh) = (k.text_size(CELL_W), k.text_size(22.0));
                move |wd| {
                    row().size(cw, wh).center().child(
                        text(wd.weekday.short_name())
                            .font(wd_font)
                            .color(wd_color)
                            .unselectable()
                            .a11y_hidden(),
                    )
                }
            })
            .render_day(move |d| {
                let c = &kit_day.c;
                let mut cell = row().size(kit_day.text_size(CELL_W), kit_day.text_size(CELL_H)).center().radius(kit_day.radius.sm);
                let (fg, font) = if d.selected && !d.day_disabled {
                    cell = cell.fill(c.bg_contrast);
                    if !d.widget_disabled {
                        cell = cell
                            .hover(kit_day.on(c.contrast_hover, c.bg_contrast))
                            .press(kit_day.on(c.contrast_pressed, c.bg_contrast));
                    }
                    (c.text_contrast, kit_day.ty.ui_medium)
                } else if d.day_disabled {
                    cell = cell.opacity(0.45);
                    (c.text_faint, kit_day.ty.ui_compact)
                } else if d.today {
                    cell = cell.border(1.0, c.border_focus);
                    if !d.widget_disabled {
                        cell = cell.hover(c.hover).press(c.pressed);
                    }
                    (c.text_strong, kit_day.ty.ui_medium)
                } else if !d.day.in_month {
                    if !d.widget_disabled {
                        cell = cell.hover(c.hover).press(c.pressed);
                    }
                    (c.text_faint, kit_day.ty.ui_compact)
                } else {
                    if !d.widget_disabled {
                        cell = cell.hover(c.hover).press(c.pressed);
                    }
                    (c.text_base, kit_day.ty.ui_compact)
                };
                if !d.widget_disabled {
                    cell = cell.focus_ring(2.0, 1.0, c.border_focus);
                }
                let day = d.day.date.day();
                let label = match DAY_LABELS.get(usize::from(day)) {
                    Some(&s) => text(s),
                    None => text(day.to_string()),
                };
                cell.child(label.font(font).color(fg).unselectable().a11y_hidden())
            })
            .build()
    }
}

#[cfg(test)]
#[path = "picker_tests.rs"]
mod tests;
