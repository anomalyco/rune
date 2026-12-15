//! Calendar date picker ([`DatePicker`]) and segmented date field with calendar popover
//! ([`DateField`]), backed by [`rune_headless::DatePicker`] and [`rune_headless::DateField`] as
//! the single source of truth for grid geometry, keyboard navigation, and WAI-ARIA wiring.

mod field;

use std::ops::RangeInclusive;

use rune::{El, Icon, Tx, col, el, icon, row, text};
use rune_headless::CalendarNavAction;

pub use self::field::DateField;
use crate::{DateValue, Kit, State, Weekday, glyphs};
pub use rune_headless::{
    CalendarDay, CalendarMonth, CalendarRangeState, DateFieldState, DateLabels, DatePickerEffect, DatePickerEvent,
    DatePickerPhase, DatePickerState, DatePopoverPhase, DateRange, DateSelectionMode, MonthGrid, RangeRole,
};

const CELL_W: f32 = 32.0;
const CELL_H: f32 = 28.0;
const CELL_GAP: f32 = 2.0;
const DAY_LABELS: [&str; 32] = [
    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16", "17", "18", "19", "20",
    "21", "22", "23", "24", "25", "26", "27", "28", "29", "30", "31",
];

fn grid_w(k: &Kit) -> f32 {
    k.text_size(CELL_W) * 7.0 + CELL_GAP * 6.0
}

/// Forwards each builder to the headless calendar it wraps (`self.inner`).
macro_rules! inner_builders {
    ($($(#[$doc:meta])* fn $name:ident $(<$g:ident: $b:lifetime>)? ($arg:ident: $ty:ty);)*) => {$(
        $(#[$doc])*
        pub fn $name $(<$g: $b>)? (mut self, $arg: $ty) -> Self {
            self.inner = self.inner.$name($arg);
            self
        }
    )*};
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

    inner_builders! {
        /// Sets an explicit key prefix for this calendar and its controls (`"{key}-prev-year"`,
        /// `"{key}-prev-month"`, `"{key}-heading"`, `"{key}-next-month"`, `"{key}-next-year"`,
        /// `"{key}-grid"`, and `"{key}-day-YYYY-MM-DD"`).
        fn key(key: impl Into<String>);
        /// Accessible name for the calendar grid (defaults to `"Calendar, <Month YYYY>"`).
        fn label(label: impl Into<String>);
        /// Supplies localized display names and accessible labels for months, weekdays, navigation
        /// buttons, day cells, and the default calendar grid name.
        fn labels(labels: DateLabels);
        /// Highlights `date` as today and marks its cell with `aria-current="date"`.
        fn today(date: DateValue);
        /// Sets the inclusive minimum selectable date.
        fn min(min: DateValue);
        /// Sets the inclusive maximum selectable date.
        fn max(max: DateValue);
        /// Sets both inclusive minimum and maximum selectable dates.
        fn range(range: RangeInclusive<DateValue>);
        /// Sets the first column weekday (overrides any [`Self::locale`]).
        fn first_day_of_week(day: Weekday);
        /// Derives the first column weekday from a BCP 47 or POSIX locale tag. Explicit
        /// [`Self::first_day_of_week`] calls take precedence regardless of call order.
        fn locale(locale: &str);
        /// Marks dates matching `f` as disabled (non-selectable, dimmed, `aria-disabled="true"`).
        fn is_disabled(f: impl Fn(DateValue) -> bool + 'static);
        /// Shows or hides the previous/next year navigation buttons in the calendar header (default `true`).
        fn year_navigation(show: bool);
    }

    crate::controls::state_setters!(
        visual_state;
        /// Forces a visual state for galleries and stories (`State::Rest` uses live interaction).
        ;
        /// Disables the entire calendar, dimming it and stripping all interaction handlers.
    );

    inner_builders! {
        /// Binds this calendar to its [`DatePickerState`] in the application state.
        fn on_edit<S: 'static>(f: impl for<'a> Fn(&'a mut S) -> &'a mut DatePickerState + 'static);
        /// Called when the user selects an enabled date via click, `Enter`, or `Space`.
        fn on_select<S: 'static>(f: impl Fn(&mut S, DateValue) + 'static);
        /// [`Self::on_select`] with access to [`Tx`].
        fn on_select_tx<S: 'static>(f: impl Fn(&mut S, DateValue, &mut Tx) + 'static);
        /// Called when the user commits a normalized [`DateRange`] via two picks in range mode.
        fn on_select_range<S: 'static>(f: impl Fn(&mut S, DateRange) + 'static);
        /// [`Self::on_select_range`] with access to [`Tx`].
        fn on_select_range_tx<S: 'static>(f: impl Fn(&mut S, DateRange, &mut Tx) + 'static);
        /// Called when the first pick in range mode anchors the start date (staying open for the
        /// second pick).
        fn on_range_anchor<S: 'static>(f: impl Fn(&mut S, DateValue) + 'static);
        /// [`Self::on_range_anchor`] with access to [`Tx`].
        fn on_range_anchor_tx<S: 'static>(f: impl Fn(&mut S, DateValue, &mut Tx) + 'static);
        /// Called when the user presses `Escape` while a calendar cell has focus (and no range
        /// anchor is currently pending).
        fn on_escape<S: 'static>(f: impl Fn(&mut S, &mut Tx) + 'static);
    }

    /// Builds the calendar element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let disabled = self.visual_state == State::Disabled;
        let heading_labels = self.inner.labels_ref().cloned();
        let wd_labels = heading_labels.clone();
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
                let title = heading_labels
                    .as_ref()
                    .map_or_else(|| month.title(), |l| l.month_title(month));
                row()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .center()
                    .child(text(title).font(heading_font).color(heading_color).unselectable())
            })
            .render_weekday({
                let (cw, wh) = (k.text_size(CELL_W), k.text_size(22.0));
                move |wd| {
                    let short = wd_labels
                        .as_ref()
                        .map_or_else(|| wd.weekday.short_name().to_owned(), |l| l.weekday_short(wd.weekday).to_owned());
                    row()
                        .size(cw, wh)
                        .center()
                        .child(text(short).font(wd_font).color(wd_color).unselectable().a11y_hidden())
                }
            })
            .render_day(move |d| {
                let c = &kit_day.c;
                let r = kit_day.radius.sm;
                let mut cell = row().size(kit_day.text_size(CELL_W), kit_day.text_size(CELL_H)).center();
                cell = match d.range_role {
                    RangeRole::Start => cell.corners([r, 0.0, 0.0, r]),
                    RangeRole::Middle => cell.corners([0.0, 0.0, 0.0, 0.0]),
                    RangeRole::End => cell.corners([0.0, r, r, 0.0]),
                    RangeRole::Single | RangeRole::None => cell.radius(r),
                };
                let (fg, font) = if d.day_disabled {
                    if d.range_role == RangeRole::Middle {
                        let alpha = if d.range_preview { 0.05 } else { 0.08 };
                        cell = cell.fill(kit_day.alpha(c.bg_contrast, alpha));
                    }
                    cell = cell.opacity(0.45);
                    (c.text_faint, kit_day.ty.ui_compact)
                } else if d.range_role.is_endpoint() {
                    if !d.range_preview || d.selected {
                        cell = cell.fill(c.bg_contrast);
                        if !d.widget_disabled {
                            cell = cell
                                .hover(kit_day.on(c.contrast_hover, c.bg_contrast))
                                .press(kit_day.on(c.contrast_pressed, c.bg_contrast));
                        }
                        (c.text_contrast, kit_day.ty.ui_medium)
                    } else {
                        cell = cell
                            .fill(kit_day.alpha(c.bg_contrast, 0.24))
                            .border(1.0, c.border_focus);
                        if !d.widget_disabled {
                            cell = cell.hover(c.hover).press(c.pressed);
                        }
                        (c.text_strong, kit_day.ty.ui_medium)
                    }
                } else if d.range_role == RangeRole::Middle {
                    let alpha = if d.range_preview { 0.08 } else { 0.14 };
                    cell = cell.fill(kit_day.alpha(c.bg_contrast, alpha));
                    if d.today {
                        cell = cell.border(1.0, c.border_focus);
                    }
                    if !d.widget_disabled {
                        cell = cell.hover(c.hover).press(c.pressed);
                    }
                    let fg = if d.today {
                        c.text_strong
                    } else if !d.day.in_month {
                        c.text_faint
                    } else {
                        c.text_base
                    };
                    let font = if d.today { kit_day.ty.ui_medium } else { kit_day.ty.ui_compact };
                    (fg, font)
                } else if d.selected {
                    cell = cell.fill(c.bg_contrast);
                    if !d.widget_disabled {
                        cell = cell
                            .hover(kit_day.on(c.contrast_hover, c.bg_contrast))
                            .press(kit_day.on(c.contrast_pressed, c.bg_contrast));
                    }
                    (c.text_contrast, kit_day.ty.ui_medium)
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

#[cfg(test)]
#[path = "locale_tests.rs"]
mod locale_tests;
