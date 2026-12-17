//! Calendar date picker ([`DatePicker`]) and segmented date field with calendar popover
//! ([`DateField`]), backed by [`rune_headless::DatePicker`] and [`rune_headless::DateField`] as
//! the single source of truth for grid geometry, keyboard navigation, and WAI-ARIA wiring.

mod field;

use std::ops::RangeInclusive;

use rune::{El, Icon, Tx, col, el, icon, row, text};
use rune_headless::CalendarNavAction;

pub use self::field::DateField;
use crate::{DateValue, FocusRingMetrics, Kit, State, Weekday, glyphs};
pub use rune_headless::{
    CalendarDay, CalendarMonth, CalendarRangeState, DateFieldState, DateLabels, DatePickerEffect,
    DatePickerEvent, DatePickerPhase, DatePickerState, DatePopoverPhase, DateRange, DateSegment,
    DateSelectionMode, MonthGrid, RangeRole, SegmentEditPhase,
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
        #[derive(Clone, Copy)]
        struct NavTokens {
            icon_muted: rune::Color,
            icon_faint: rune::Color,
            btn_side: f32,
            radius_sm: f32,
            icon_size: f32,
            hover: rune::Color,
            pressed: rune::Color,
            hover_motion: Option<(rune::Anim, rune::Anim)>,
            press_motion: Option<(rune::Anim, rune::Anim)>,
        }
        #[derive(Clone, Copy)]
        struct DayTokens {
            cell_w: f32,
            cell_h: f32,
            radius_sm: f32,
            ui_compact: rune::TextStyle,
            ui_medium: rune::TextStyle,
            bg_contrast: rune::Color,
            text_base: rune::Color,
            text_strong: rune::Color,
            text_faint: rune::Color,
            text_contrast: rune::Color,
            border_focus: rune::Color,
            focus_ring: FocusRingMetrics,
            hover: rune::Color,
            pressed: rune::Color,
            contrast_hover: rune::Color,
            contrast_pressed: rune::Color,
            mid_disabled_preview: rune::Color,
            mid_disabled: rune::Color,
            end_preview: rune::Color,
            mid_preview: rune::Color,
            mid: rune::Color,
        }

        let disabled = self.visual_state == State::Disabled;
        let shared_labels: Option<std::rc::Rc<DateLabels>> = self.inner.labels_ref().cloned().map(std::rc::Rc::new);
        let heading_labels = shared_labels.clone();
        let wd_labels = shared_labels;
        let nav_tok = NavTokens {
            icon_muted: k.c.icon_muted,
            icon_faint: k.c.icon_faint,
            btn_side: k.text_size(24.0),
            radius_sm: k.radius.sm,
            icon_size: k.text_size(14.0),
            hover: k.c.hover,
            pressed: k.c.pressed,
            hover_motion: k.motion.hover,
            press_motion: k.motion.press,
        };
        let heading_font = k.ty.ui_medium;
        let heading_color = k.c.text_strong;
        let wd_font = k.ty.small_medium;
        let wd_color = k.c.text_muted;
        let day_tok = DayTokens {
            cell_w: k.text_size(CELL_W),
            cell_h: k.text_size(CELL_H),
            radius_sm: k.radius.sm,
            ui_compact: k.ty.ui_compact,
            ui_medium: k.ty.ui_medium,
            bg_contrast: k.c.bg_contrast,
            text_base: k.c.text_base,
            text_strong: k.c.text_strong,
            text_faint: k.c.text_faint,
            text_contrast: k.c.text_contrast,
            border_focus: k.c.border_focus,
            focus_ring: k.focus_ring_metrics_or(FocusRingMetrics { width: 2.0, offset: 1.0 }),
            hover: k.c.hover,
            pressed: k.c.pressed,
            contrast_hover: k.on(k.c.contrast_hover, k.c.bg_contrast),
            contrast_pressed: k.on(k.c.contrast_pressed, k.c.bg_contrast),
            mid_disabled_preview: k.alpha(k.c.bg_contrast, 0.05),
            mid_disabled: k.alpha(k.c.bg_contrast, 0.08),
            end_preview: k.alpha(k.c.bg_contrast, 0.24),
            mid_preview: k.alpha(k.c.bg_contrast, 0.08),
            mid: k.alpha(k.c.bg_contrast, 0.14),
        };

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
                let (cw, ch) = (day_tok.cell_w, day_tok.cell_h);
                move || el().size(cw, ch)
            })
            .render_nav(move |nav| {
                let glyph: &'static Icon = match nav.action {
                    CalendarNavAction::PrevYear => &glyphs::CHEVRONS_LEFT,
                    CalendarNavAction::PrevMonth => &glyphs::CHEVRON_LEFT,
                    CalendarNavAction::NextMonth => &glyphs::CHEVRON_RIGHT,
                    CalendarNavAction::NextYear => &glyphs::CHEVRONS_RIGHT,
                };
                let color = if nav.active { nav_tok.icon_muted } else { nav_tok.icon_faint };
                let btn = row()
                    .size(nav_tok.btn_side, nav_tok.btn_side)
                    .center()
                    .radius(nav_tok.radius_sm)
                    .child(icon(glyph, nav_tok.icon_size).color(color));
                if !nav.active {
                    return btn.opacity(0.45);
                }
                let mut btn = btn.hover(nav_tok.hover).press(crate::press_over(nav_tok.hover, nav_tok.pressed));
                if let Some((enter, exit)) = nav_tok.hover_motion {
                    btn = btn.token_hover_motion(enter, exit);
                }
                if let Some((down, up)) = nav_tok.press_motion {
                    btn = btn.token_press_motion(down, up);
                }
                btn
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
                let (cw, wh) = (day_tok.cell_w, k.text_size(22.0));
                move |wd| {
                    let short = wd_labels
                        .as_deref()
                        .map_or(wd.weekday.short_name(), |l| l.weekday_short(wd.weekday));
                    row()
                        .size(cw, wh)
                        .center()
                        .child(text(short).font(wd_font).color(wd_color).unselectable().a11y_hidden())
                }
            })
            .render_day(move |d| {
                let r = day_tok.radius_sm;
                let mut cell = row().size(day_tok.cell_w, day_tok.cell_h).center();
                cell = match d.range_role {
                    RangeRole::Start => cell.corners([r, 0.0, 0.0, r]),
                    RangeRole::Middle => cell.corners([0.0, 0.0, 0.0, 0.0]),
                    RangeRole::End => cell.corners([0.0, r, r, 0.0]),
                    RangeRole::Single | RangeRole::None => cell.radius(r),
                };
                let (fg, font) = if d.day_disabled {
                    if d.range_role == RangeRole::Middle {
                        cell = cell.fill(if d.range_preview { day_tok.mid_disabled_preview } else { day_tok.mid_disabled });
                    }
                    cell = cell.opacity(0.45);
                    (day_tok.text_faint, day_tok.ui_compact)
                } else if d.range_role.is_endpoint() {
                    if !d.range_preview || d.selected {
                        cell = cell.fill(day_tok.bg_contrast);
                        if !d.widget_disabled {
                            cell = cell
                                .hover(day_tok.contrast_hover)
                                .press(day_tok.contrast_pressed);
                        }
                        (day_tok.text_contrast, day_tok.ui_medium)
                    } else {
                        cell = cell
                            .fill(day_tok.end_preview)
                            .border(1.0, day_tok.border_focus);
                        if !d.widget_disabled {
                            cell = cell.hover(day_tok.hover).press(day_tok.pressed);
                        }
                        (day_tok.text_strong, day_tok.ui_medium)
                    }
                } else if d.range_role == RangeRole::Middle {
                    cell = cell.fill(if d.range_preview { day_tok.mid_preview } else { day_tok.mid });
                    if d.today {
                        cell = cell.border(1.0, day_tok.border_focus);
                    }
                    if !d.widget_disabled {
                        cell = cell.hover(day_tok.hover).press(day_tok.pressed);
                    }
                    let fg = if d.today {
                        day_tok.text_strong
                    } else if !d.day.in_month {
                        day_tok.text_faint
                    } else {
                        day_tok.text_base
                    };
                    let font = if d.today { day_tok.ui_medium } else { day_tok.ui_compact };
                    (fg, font)
                } else if d.selected {
                    cell = cell.fill(day_tok.bg_contrast);
                    if !d.widget_disabled {
                        cell = cell
                            .hover(day_tok.contrast_hover)
                            .press(day_tok.contrast_pressed);
                    }
                    (day_tok.text_contrast, day_tok.ui_medium)
                } else if d.today {
                    cell = cell.border(1.0, day_tok.border_focus);
                    if !d.widget_disabled {
                        cell = cell.hover(day_tok.hover).press(day_tok.pressed);
                    }
                    (day_tok.text_strong, day_tok.ui_medium)
                } else if !d.day.in_month {
                    if !d.widget_disabled {
                        cell = cell.hover(day_tok.hover).press(day_tok.pressed);
                    }
                    (day_tok.text_faint, day_tok.ui_compact)
                } else {
                    if !d.widget_disabled {
                        cell = cell.hover(day_tok.hover).press(day_tok.pressed);
                    }
                    (day_tok.text_base, day_tok.ui_compact)
                };
                if !d.widget_disabled {
                    cell = cell.focus_ring(day_tok.focus_ring.width, day_tok.focus_ring.offset, day_tok.border_focus);
                }
                let day = d.day.date.day();
                let label = match DAY_LABELS.get(usize::from(day)) {
                    Some(&s) => text(s),
                    None => text(format_args!("{day}")),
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
