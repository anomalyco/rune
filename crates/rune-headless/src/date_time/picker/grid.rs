//! Month-grid assembly helper shared by single-month and multi-month [`super::DatePicker`] views.

use rune::{Current, El, col, el, row, text};

use super::super::calendar::{
    CalendarDayState, CalendarMonth, CalendarWeekdayState, DateConstraints, MonthGrid, day_key,
};
use super::super::labels::DateLabels;
use super::super::picker_state::DatePickerState;
use super::super::range::{RangeRole, range_cell_description, range_grid_status};
use super::super::value::DateValue;
use super::{PickerWiring, RenderDay, RenderEmptyCell, RenderWeekRow, RenderWeekday};

pub(super) struct GridBuildCtx<'a> {
    pub state: &'a DatePickerState,
    pub prefix: &'a str,
    pub month_prefix: &'a str,
    pub month: CalendarMonth,
    pub roving: DateValue,
    pub today: Option<DateValue>,
    pub disabled: bool,
    pub range_mode: bool,
    pub multi_month: bool,
    pub attach_status: bool,
    pub explicit_label: Option<&'a str>,
    pub labels: Option<&'a DateLabels>,
    pub constraints: &'a DateConstraints,
    pub wire: Option<&'a PickerWiring>,
    pub grid_container: Option<El>,
    pub weekdays_row: Option<El>,
    pub render_week_row: Option<&'a RenderWeekRow>,
    pub render_weekday: Option<&'a RenderWeekday>,
    pub render_day: Option<&'a RenderDay>,
    pub render_empty_cell: Option<&'a RenderEmptyCell>,
}

pub(super) fn build_month_grid(ctx: GridBuildCtx<'_>, grid: MonthGrid) -> El {
    let labels = ctx.labels;
    let heading_title = labels.map_or_else(|| ctx.month.title(), |l| l.month_title(ctx.month));
    let has_explicit_label = ctx.explicit_label.is_some();
    let grid_label = match ctx.explicit_label {
        Some(l) => l.to_owned(),
        None => labels.map_or_else(
            || ["Calendar, ", heading_title.as_str()].concat(),
            |l| l.grid_label(ctx.month),
        ),
    };
    let mp = ctx.month_prefix;
    let mut weekday_row = ctx
        .weekdays_row
        .unwrap_or_else(row)
        .key([mp, "-weekdays"].concat())
        .role("row")
        .row_index(1);
    for (col_idx, wd) in grid.weekdays.into_iter().enumerate() {
        let info = CalendarWeekdayState {
            weekday: wd,
            col_index: col_idx,
            aria_col_index: col_idx + 1,
        };
        let wd_short = labels.map_or(wd.short_name(), |l| l.weekday_short(wd));
        let wd_full = labels.map_or(wd.full_name(), |l| l.weekday_full(wd));
        let visual = match ctx.render_weekday {
            Some(f) => f(info),
            None => row().child(text(wd_short.to_owned()).unselectable().a11y_hidden()),
        };
        let mut col_hdr = visual
            .key(format!("{mp}-wd-{col_idx}"))
            .role("columnheader")
            .row_index(1)
            .column_index(col_idx + 1);
        if col_hdr.label_ref().is_none_or(|l| l.trim().is_empty()) {
            col_hdr = col_hdr.label(wd_full);
        }
        weekday_row = weekday_row.child(col_hdr);
    }

    let mut grid_col = ctx
        .grid_container
        .unwrap_or_else(col)
        .key([mp, "-grid"].concat())
        .role("grid")
        .row_count(7)
        .column_count(7)
        .child(weekday_row);
    if has_explicit_label || grid_col.label_ref().is_none_or(|l| l.trim().is_empty()) {
        grid_col = grid_col.label(grid_label);
    }
    if ctx.range_mode {
        grid_col = grid_col.multiselectable(true);
        if ctx.attach_status
            && let Some(status) = range_grid_status(ctx.state.range_state(), labels)
        {
            grid_col = grid_col.description(status);
        }
    }

    for (week_idx, week) in grid.weeks.into_iter().enumerate() {
        let a11y_row = week_idx + 2;
        let mut week_row = match ctx.render_week_row {
            Some(f) => f(week_idx),
            None => row(),
        }
        .key(format!("{mp}-week-{week_idx}"))
        .role("row")
        .row_index(a11y_row);

        for (col_idx, cell) in week.into_iter().enumerate() {
            let day = cell.filter(|d| !ctx.multi_month || d.in_month);
            let Some(day) = day else {
                let empty = match ctx.render_empty_cell {
                    Some(f) => f(),
                    None => el(),
                };
                week_row = week_row.child(empty.a11y_hidden());
                continue;
            };
            let day_disabled = ctx.constraints.is_disabled(day.date);
            let (range_role, range_preview, is_selected) = if ctx.range_mode {
                let (role, preview) = ctx.state.range_state().day_role(day.date);
                let sel = !day_disabled && ctx.state.range_state().is_selected(day.date);
                (role, preview, sel)
            } else {
                (RangeRole::None, false, ctx.state.selected() == Some(day.date))
            };
            let is_today = ctx.today == Some(day.date);
            let is_roving = day.date == ctx.roving;
            let info = CalendarDayState {
                day,
                row_index: a11y_row,
                column_index: col_idx + 1,
                selected: is_selected,
                range_role,
                range_preview,
                today: is_today,
                day_disabled,
                widget_disabled: ctx.disabled,
                roving: is_roving,
            };
            let visual = match ctx.render_day {
                Some(f) => f(info),
                None => row().child(text(day.date.day().to_string()).unselectable().a11y_hidden()),
            };
            let mut cell_el = visual
                .key(day_key(ctx.prefix, day.date))
                .role("gridcell")
                .row_index(a11y_row)
                .column_index(col_idx + 1)
                .focus_selected(is_selected);
            if cell_el.label_ref().is_none_or(|l| l.trim().is_empty()) {
                let day_label =
                    labels.map_or_else(|| day.date.full_label(), |l| l.day_label(day.date));
                cell_el = cell_el.label(day_label);
            }
            if ctx.range_mode
                && let Some(desc) = range_cell_description(range_role, range_preview, labels)
            {
                cell_el = cell_el.description(desc.into_owned());
            }
            if is_today {
                cell_el = cell_el.current(Current::Date);
            }
            if ctx.disabled {
                cell_el = cell_el.disabled(true);
            } else {
                cell_el = cell_el.focusable(true).tab_index(if is_roving { 0 } else { -1 });
                if day_disabled {
                    cell_el = cell_el.aria_disabled(true);
                } else {
                    cell_el = cell_el.hit();
                }
            }
            if let Some(w) = ctx.wire {
                cell_el = w.bind_day(cell_el, day.date, day_disabled);
            }
            week_row = week_row.child(cell_el);
        }
        grid_col = grid_col.child(week_row);
    }

    grid_col
}
