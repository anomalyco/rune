//! Headless month-grid calendar [`DatePicker`] primitive (`role="grid"`, `role="columnheader"`,
//! `role="gridcell"`, `LiveRegion::Polite` month heading, roving `tab_index`, RTL keyboard nav,
//! `min`/`max` bounds, custom disabled-date predicates, and optional two-pick range selection)
//! with zero default visual chrome.

use std::ops::RangeInclusive;
use std::rc::Rc;

mod grid;

use rune::{
    BoolHandler, El, KeyHandler, LiveRegion, PointerHandler, StateAccess, Tx, TxHandler, col, row,
    text,
};

use self::grid::{GridBuildCtx, build_month_grid};
use super::bind::{SelectFn, erase_notify, erase_opt_lens, erase_tx};
pub use super::calendar::{
    CalendarDayState, CalendarNavAction, CalendarNavState, CalendarWeekdayState,
};
use super::calendar::{CalendarMonth, DateConstraints, DisabledDateFn, MonthGrid, day_key};
use super::keys::picker_key_event;
use super::labels::DateLabels;
use super::picker_state::{DatePickerEffect, DatePickerEvent, DatePickerState};
pub(crate) use super::popover::{DatePickerEmbed, DatePickerPopover};
use super::range::{
    DateRange, range_anchor_announcement, range_cancelled_announcement, range_commit_announcement,
};
use super::value::{DateValue, Weekday};
use crate::{Lens, Notify, OptionalLens, nonblank, pin_opt_lens};

type RenderNav = Box<dyn Fn(CalendarNavState<'_>) -> El>;
type RenderHeading = Box<dyn Fn(CalendarMonth) -> El>;
pub(super) type RenderWeekday = Box<dyn Fn(CalendarWeekdayState) -> El>;
pub(super) type RenderDay = Box<dyn Fn(CalendarDayState) -> El>;
pub(super) type RenderEmptyCell = Box<dyn Fn() -> El>;
pub(super) type RenderWeekRow = Box<dyn Fn(usize) -> El>;
type RenderMonthContainer = Box<dyn Fn(CalendarMonth, usize) -> El>;
type RenderPaneContainer = Box<dyn Fn(usize) -> El>;

/// Headless month-grid calendar builder (`role="grid"` with `role="columnheader"` weekdays and
/// `role="gridcell"` days) with zero default visual chrome.
pub struct DatePicker {
    state: DatePickerState,
    key: Option<String>,
    label: Option<String>,
    labels: Option<DateLabels>,
    today: Option<DateValue>,
    min: Option<DateValue>,
    max: Option<DateValue>,
    explicit_first_day: Option<Weekday>,
    locale_first_day: Option<Weekday>,
    is_disabled: Option<DisabledDateFn>,
    min_span: Option<u32>,
    max_span: Option<u32>,
    allow_disabled_in_range: bool,
    months: usize,
    year_navigation: bool,
    disabled: bool,
    lens: Option<OptionalLens<DatePickerState>>,
    on_select: Option<SelectFn<DateValue>>,
    on_select_range: Option<SelectFn<DateRange>>,
    on_range_anchor: Option<SelectFn<DateValue>>,
    on_range_cancel: Option<TxHandler>,
    on_escape: Option<TxHandler>,
    root_container: Option<El>,
    header_container: Option<El>,
    months_container: Option<El>,
    render_month_container: Option<RenderMonthContainer>,
    grid_container: Option<El>,
    render_grid_container: Option<RenderPaneContainer>,
    weekdays_row: Option<El>,
    render_weekdays_row: Option<RenderPaneContainer>,
    render_week_row: Option<RenderWeekRow>,
    render_nav: Option<RenderNav>,
    render_heading: Option<RenderHeading>,
    render_weekday: Option<RenderWeekday>,
    render_day: Option<RenderDay>,
    render_empty_cell: Option<RenderEmptyCell>,
}

impl DatePicker {
    /// Creates a headless month calendar displaying `state`.
    pub fn new(state: &DatePickerState) -> DatePicker {
        DatePicker {
            state: state.clone(),
            key: None,
            label: None,
            labels: None,
            today: None,
            min: None,
            max: None,
            explicit_first_day: None,
            locale_first_day: None,
            is_disabled: None,
            min_span: None,
            max_span: None,
            allow_disabled_in_range: true,
            months: 1,
            year_navigation: true,
            disabled: false,
            lens: None,
            on_select: None,
            on_select_range: None,
            on_range_anchor: None,
            on_range_cancel: None,
            on_escape: None,
            root_container: None,
            header_container: None,
            months_container: None,
            render_month_container: None,
            grid_container: None,
            render_grid_container: None,
            weekdays_row: None,
            render_weekdays_row: None,
            render_week_row: None,
            render_nav: None,
            render_heading: None,
            render_weekday: None,
            render_day: None,
            render_empty_cell: None,
        }
    }

    pub(crate) fn with_erased(state: &DatePickerState, embed: DatePickerEmbed) -> DatePicker {
        let mut p = DatePicker::new(state);
        p.key = Some(embed.key);
        p.label = embed.label.and_then(nonblank);
        p.labels = embed.labels;
        p.today = embed.today;
        p.min = embed.min;
        p.max = embed.max;
        p.explicit_first_day = Some(embed.first_day_of_week);
        p.is_disabled = embed.is_disabled;
        p.year_navigation = embed.year_navigation;
        p.lens = embed.lens;
        p.on_select = embed.on_select;
        p.on_escape = embed.on_escape;
        p
    }

    /// Sets an explicit key prefix (`"{key}-prev-year"`, `"{key}-prev-month"`, `"{key}-heading"`,
    /// `"{key}-next-month"`, `"{key}-next-year"`, `"{key}-grid"`, `"{key}-day-YYYY-MM-DD"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Accessible name for the calendar grid (defaults to `"Calendar, <Month YYYY>"`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Supplies localized display names and accessible labels for months, weekdays, navigation
    /// buttons, day cells, and the default calendar grid name.
    pub fn labels(mut self, labels: DateLabels) -> Self {
        self.labels = Some(labels);
        self
    }

    /// Reference to the configured [`DateLabels`], if any.
    pub fn labels_ref(&self) -> Option<&DateLabels> {
        self.labels.as_ref()
    }

    /// Highlights `date` as today (`aria-current="date"`).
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

    /// Sets the first column weekday (overrides any [`Self::locale`]).
    pub fn first_day_of_week(mut self, day: Weekday) -> Self {
        self.explicit_first_day = Some(day);
        self
    }

    /// Derives the first column weekday from a BCP 47 or POSIX locale tag. Explicit
    /// [`Self::first_day_of_week`] calls take precedence regardless of call order.
    pub fn locale(mut self, locale: &str) -> Self {
        self.locale_first_day = Weekday::try_first_day_from_locale(locale);
        self
    }

    /// Marks dates matching `f` as disabled (`aria-disabled="true"`, non-selectable).
    pub fn is_disabled(mut self, f: impl Fn(DateValue) -> bool + 'static) -> Self {
        self.is_disabled = Some(Rc::new(f));
        self
    }

    /// Sets the inclusive minimum number of calendar days required for a range selection (clamped
    /// to at least `1`). Candidate end dates that would yield a shorter span are not previewed or
    /// committed while awaiting the second pick.
    pub fn min_span(mut self, days: u32) -> Self {
        self.min_span = Some(days.max(1));
        self
    }

    /// Sets the inclusive maximum number of calendar days allowed for a range selection (clamped
    /// to at least `1`). If both [`Self::min_span`] and `max_span` are set with `min > max`,
    /// `max_span` is normalized up to `min_span`.
    pub fn max_span(mut self, days: u32) -> Self {
        self.max_span = Some(days.max(1));
        self
    }

    /// Controls whether a selected or previewed range may span across interior dates rejected by
    /// [`Self::is_disabled`]. Defaults to `true` (only endpoints are checked). Set to `false` to
    /// reject ranges containing any disabled day strictly between `start` and `end`. Without a
    /// custom [`Self::is_disabled`] predicate (only `min`/`max` bounds), validation is `O(1)` for
    /// any span; with a custom predicate, `min_span`/`max_span` are checked first and interior
    /// scanning is capped at 3,660 days (~10 years), failing closed for wider spans.
    pub fn allow_disabled_in_range(mut self, allow: bool) -> Self {
        self.allow_disabled_in_range = allow;
        self
    }

    /// Number of consecutive months to display side by side sharing roving focus and range preview
    /// (default `1`, clamped to `1..=12`).
    ///
    /// When `count > 1`, outside-month padding cells are rendered as hidden empty placeholders so
    /// every visible day keeps a unique `day_key(prefix, date)`, pane `0` keeps `{prefix}-grid`
    /// and `{prefix}-heading`, and additional panes use `{prefix}-month-{i}-grid` and
    /// `{prefix}-month-{i}-heading`.
    pub fn months(mut self, count: usize) -> Self {
        self.months = count.clamp(1, 12);
        self
    }

    /// Shows or hides the previous/next year header buttons (default `true`).
    ///
    /// When `false`, only month navigation buttons are rendered; `Shift+PageUp` /
    /// `Shift+PageDown` keyboard year paging on day cells remains active.
    pub fn year_navigation(mut self, show: bool) -> Self {
        self.year_navigation = show;
        self
    }

    /// Disables the entire calendar and strips all interaction handlers.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Binds this calendar to its [`DatePickerState`] in the application state.
    pub fn on_edit<S: 'static>(self, f: impl for<'a> Fn(&'a mut S) -> &'a mut DatePickerState + 'static) -> Self {
        self.on_edit_opt_lens(erase_opt_lens::<S, DatePickerState>(move |s| Some(f(s))))
    }
    /// Binds this calendar to an optional [`DatePickerState`] (such as inside a popover phase).
    pub fn on_edit_opt<S: 'static>(self, f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut DatePickerState> + 'static) -> Self {
        self.on_edit_opt_lens(erase_opt_lens::<S, DatePickerState>(f))
    }
    /// Installs a pre-erased [`Lens<DatePickerState>`].
    pub fn on_edit_lens(self, lens: Lens<DatePickerState>) -> Self {
        self.on_edit_opt_lens(Rc::new(pin_opt_lens(move |s| Some(lens(s)))))
    }
    /// Installs a pre-erased [`OptionalLens<DatePickerState>`].
    pub fn on_edit_opt_lens(mut self, lens: OptionalLens<DatePickerState>) -> Self { self.lens = Some(lens); self }
    /// Called when the user selects an enabled date via click, `Enter`, or `Space` (single-date mode).
    pub fn on_select<S: 'static>(self, f: impl Fn(&mut S, DateValue) + 'static) -> Self { self.on_select_tx(move |s: &mut S, d, _| f(s, d)) }
    /// [`Self::on_select`] with access to [`Tx`].
    pub fn on_select_tx<S: 'static>(self, f: impl Fn(&mut S, DateValue, &mut Tx) + 'static) -> Self { self.on_select_handler(erase_notify(f)) }
    /// Installs a pre-erased single-date selection callback.
    pub fn on_select_handler(mut self, handler: Notify<DateValue>) -> Self { self.on_select = Some(handler); self }
    /// Called when the user commits a normalized [`DateRange`] via two picks in range mode.
    pub fn on_select_range<S: 'static>(self, f: impl Fn(&mut S, DateRange) + 'static) -> Self { self.on_select_range_tx(move |s: &mut S, r, _| f(s, r)) }
    /// [`Self::on_select_range`] with access to [`Tx`].
    pub fn on_select_range_tx<S: 'static>(self, f: impl Fn(&mut S, DateRange, &mut Tx) + 'static) -> Self { self.on_select_range_handler(erase_notify(f)) }
    /// Installs a pre-erased range selection callback.
    pub fn on_select_range_handler(mut self, handler: Notify<DateRange>) -> Self { self.on_select_range = Some(handler); self }
    /// Called when the first pick in range mode anchors the start date (staying open for the second pick).
    pub fn on_range_anchor<S: 'static>(self, f: impl Fn(&mut S, DateValue) + 'static) -> Self { self.on_range_anchor_tx(move |s: &mut S, d, _| f(s, d)) }
    /// [`Self::on_range_anchor`] with access to [`Tx`].
    pub fn on_range_anchor_tx<S: 'static>(self, f: impl Fn(&mut S, DateValue, &mut Tx) + 'static) -> Self { self.on_range_anchor_handler(erase_notify(f)) }
    /// Installs a pre-erased range-anchor callback.
    pub fn on_range_anchor_handler(mut self, handler: Notify<DateValue>) -> Self { self.on_range_anchor = Some(handler); self }
    /// Called when `Escape` cancels an in-progress range anchor (the picker stays open and
    /// [`Self::on_escape`] is not invoked for that press).
    pub fn on_range_cancel<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self { self.on_range_cancel_handler(erase_tx(f)) }
    /// Installs a pre-erased range-cancel [`TxHandler`].
    pub fn on_range_cancel_handler(mut self, handler: TxHandler) -> Self { self.on_range_cancel = Some(handler); self }
    /// Called when the user presses `Escape` while a calendar cell has focus (and no range anchor is pending).
    pub fn on_escape<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self { self.on_escape_handler(erase_tx(f)) }
    /// Installs a pre-erased `Escape` dismissal [`TxHandler`].
    pub fn on_escape_handler(mut self, handler: TxHandler) -> Self { self.on_escape = Some(handler); self }

    /// Supplies a custom root container [`El`] (defaults to unstyled `col()`).
    pub fn root_container(mut self, container: El) -> Self {
        self.root_container = Some(container);
        self
    }

    /// Supplies a custom header container [`El`] (defaults to unstyled `row()`).
    pub fn header_container(mut self, container: El) -> Self {
        self.header_container = Some(container);
        self
    }

    /// Supplies a custom container [`El`] wrapping the side-by-side month panes when
    /// [`Self::months`] is greater than `1` (defaults to unstyled `row()`).
    pub fn months_container(mut self, container: El) -> Self {
        self.months_container = Some(container);
        self
    }

    /// Render-prop slot creating each month pane container `(month, pane_index)` when
    /// [`Self::months`] is greater than `1` (defaults to unstyled `col()`).
    pub fn render_month_container(
        mut self,
        render: impl Fn(CalendarMonth, usize) -> El + 'static,
    ) -> Self {
        self.render_month_container = Some(Box::new(render));
        self
    }

    /// Supplies a custom grid container [`El`] (defaults to unstyled `col()`). For multi-month
    /// pickers, prefer [`Self::render_grid_container`].
    pub fn grid_container(mut self, container: El) -> Self {
        self.grid_container = Some(container);
        self
    }

    /// Render-prop slot creating the grid container for month pane `pane_index` (defaults to
    /// [`Self::grid_container`] on pane `0`, else unstyled `col()`).
    pub fn render_grid_container(mut self, render: impl Fn(usize) -> El + 'static) -> Self {
        self.render_grid_container = Some(Box::new(render));
        self
    }

    /// Supplies a custom weekday header row [`El`] (defaults to unstyled `row()`). For multi-month
    /// pickers, prefer [`Self::render_weekdays_row`].
    pub fn weekdays_row(mut self, container: El) -> Self {
        self.weekdays_row = Some(container);
        self
    }

    /// Render-prop slot creating the weekday header row for month pane `pane_index` (defaults to
    /// [`Self::weekdays_row`] on pane `0`, else unstyled `row()`).
    pub fn render_weekdays_row(mut self, render: impl Fn(usize) -> El + 'static) -> Self {
        self.render_weekdays_row = Some(Box::new(render));
        self
    }

    /// Render-prop slot creating each week row container (`0..6`).
    pub fn render_week_row(mut self, render: impl Fn(usize) -> El + 'static) -> Self {
        self.render_week_row = Some(Box::new(render));
        self
    }

    /// Render-prop slot for each header navigation button (`prev-year`, `prev-month`, etc.).
    pub fn render_nav(mut self, render: impl Fn(CalendarNavState<'_>) -> El + 'static) -> Self {
        self.render_nav = Some(Box::new(render));
        self
    }

    /// Render-prop slot for the live-region month heading (`"April 2026"`).
    pub fn render_heading(mut self, render: impl Fn(CalendarMonth) -> El + 'static) -> Self {
        self.render_heading = Some(Box::new(render));
        self
    }

    /// Render-prop slot for each weekday column header.
    pub fn render_weekday(mut self, render: impl Fn(CalendarWeekdayState) -> El + 'static) -> Self {
        self.render_weekday = Some(Box::new(render));
        self
    }

    /// Render-prop slot for each day `gridcell`.
    pub fn render_day(mut self, render: impl Fn(CalendarDayState) -> El + 'static) -> Self {
        self.render_day = Some(Box::new(render));
        self
    }

    /// Render-prop slot for out-of-range padding cells (before `0001-01-01` or after `9999-12-31`).
    pub fn render_empty_cell(mut self, render: impl Fn() -> El + 'static) -> Self {
        self.render_empty_cell = Some(Box::new(render));
        self
    }

    /// Builds the headless calendar [`El`] with full WAI-ARIA `grid` / `gridcell` wiring.
    pub fn build(mut self) -> El {
        let disabled = self.disabled;
        let range_mode = self.state.is_range_mode();
        let constraints = DateConstraints::normalized(self.min, self.max, self.is_disabled.take())
            .with_range_rules(self.min_span, self.max_span, self.allow_disabled_in_range);
        let prefix = self.key.take().unwrap_or_else(|| format!("date-picker-{}", self.state.id));
        let first_day_of_week = self
            .explicit_first_day
            .or(self.locale_first_day)
            .unwrap_or(Weekday::Sunday);
        let visible_months = self.state.visible_months(self.months);
        let multi_month = self.months > 1;
        let first_month = visible_months[0];
        let last_month = visible_months.last().copied().unwrap_or(first_month);
        let grids: Vec<(CalendarMonth, MonthGrid)> = visible_months
            .iter()
            .copied()
            .map(|m| (m, MonthGrid::build(m, first_day_of_week)))
            .collect();
        let focused = self.state.focused();
        let roving = if multi_month {
            if visible_months.iter().any(|&m| m == CalendarMonth::from_date(focused)) {
                focused
            } else {
                first_month.first_day()
            }
        } else if grids[0].1.contains(focused) {
            focused
        } else {
            first_month.first_day()
        };

        let wire = (!disabled)
            .then(|| {
                let lens = self.lens.as_ref()?;
                Some(PickerWiring {
                    lens: Rc::clone(lens),
                    on_select: self.on_select.clone(),
                    on_select_range: self.on_select_range.clone(),
                    on_range_anchor: self.on_range_anchor.clone(),
                    on_range_cancel: self.on_range_cancel.clone(),
                    on_escape: self.on_escape.clone(),
                    first_day_of_week,
                    constraints: constraints.clone(),
                    labels: self.labels.clone(),
                    prefix: Rc::from(prefix.as_str()),
                    range_mode,
                    visible_months: self.months,
                })
            })
            .flatten();

        let labels = self.labels.as_ref();
        let make_heading = |m: CalendarMonth, mp: &str| {
            let title = labels.map_or_else(|| m.title(), |l| l.month_title(m));
            let visual = match &self.render_heading {
                Some(f) => f(m),
                None => row().child(text(title).unselectable()),
            };
            visual.key([mp, "-heading"].concat()).live_region(LiveRegion::Polite)
        };
        let make_nav = |action: CalendarNavAction, enabled: bool| {
            let active = enabled && !disabled;
            let nav_label = labels.map_or(action.label(), |l| l.nav_label(action));
            let info = CalendarNavState {
                action,
                label: nav_label,
                enabled,
                widget_disabled: disabled,
                active,
            };
            let visual = match &self.render_nav {
                Some(f) => f(info),
                None => row().child(text(action.default_text()).unselectable().a11y_hidden()),
            };
            let mut btn = visual
                .key([prefix.as_str(), "-", action.key_suffix()].concat())
                .role("button")
                .disabled(!active);
            if btn.label_ref().is_none_or(|l| l.trim().is_empty()) {
                btn = btn.label(nav_label);
            }
            if active {
                btn = btn.focusable(true).hit();
                if let Some(w) = &wire {
                    btn = w.bind_nav(btn, action.event());
                }
            }
            btn
        };

        let mut header = self
            .header_container
            .take()
            .unwrap_or_else(row)
            .key([prefix.as_str(), "-header"].concat());
        if self.year_navigation {
            header = header.child(make_nav(
                CalendarNavAction::PrevYear,
                constraints.can_go_prev_year(first_month),
            ));
        }
        header = header.child(make_nav(
            CalendarNavAction::PrevMonth,
            constraints.can_go_prev_month(first_month),
        ));
        if !multi_month {
            header = header.child(make_heading(first_month, &prefix));
        }
        header = header.child(make_nav(
            CalendarNavAction::NextMonth,
            constraints.can_go_next_month(last_month),
        ));
        if self.year_navigation {
            header = header.child(make_nav(
                CalendarNavAction::NextYear,
                constraints.can_go_next_year(last_month),
            ));
        }

        let explicit_label = self.label.as_deref();
        let mut grid_container_0 = self.grid_container.take();
        let mut weekdays_row_0 = self.weekdays_row.take();
        let mut root = self
            .root_container
            .take()
            .unwrap_or_else(col)
            .key(prefix.as_str())
            .disabled(disabled)
            .child(header);

        if !multi_month {
            if let Some((m, grid)) = grids.into_iter().next() {
                let grid_el = build_month_grid(
                    GridBuildCtx {
                        state: &self.state,
                        prefix: &prefix,
                        month_prefix: &prefix,
                        month: m,
                        roving,
                        today: self.today,
                        disabled,
                        range_mode,
                        multi_month: false,
                        attach_status: true,
                        explicit_label,
                        labels,
                        constraints: &constraints,
                        wire: wire.as_ref(),
                        grid_container: self
                            .render_grid_container
                            .as_ref()
                            .map(|f| f(0))
                            .or(grid_container_0),
                        weekdays_row: self
                            .render_weekdays_row
                            .as_ref()
                            .map(|f| f(0))
                            .or(weekdays_row_0),
                        render_week_row: self.render_week_row.as_ref(),
                        render_weekday: self.render_weekday.as_ref(),
                        render_day: self.render_day.as_ref(),
                        render_empty_cell: self.render_empty_cell.as_ref(),
                    },
                    grid,
                );
                root = root.child(grid_el);
            }
        } else {
            let mut panes = self
                .months_container
                .take()
                .unwrap_or_else(row)
                .key([prefix.as_str(), "-months"].concat());
            for (idx, (m, grid)) in grids.into_iter().enumerate() {
                let mp_owned =
                    if idx == 0 { prefix.clone() } else { format!("{prefix}-month-{idx}") };
                let heading = make_heading(m, &mp_owned);
                let grid_el = build_month_grid(
                    GridBuildCtx {
                        state: &self.state,
                        prefix: &prefix,
                        month_prefix: &mp_owned,
                        month: m,
                        roving,
                        today: self.today,
                        disabled,
                        range_mode,
                        multi_month: true,
                        attach_status: idx == 0,
                        explicit_label: if idx == 0 { explicit_label } else { None },
                        labels,
                        constraints: &constraints,
                        wire: wire.as_ref(),
                        grid_container: self
                            .render_grid_container
                            .as_ref()
                            .map(|f| f(idx))
                            .or_else(|| (idx == 0).then(|| grid_container_0.take()).flatten()),
                        weekdays_row: self
                            .render_weekdays_row
                            .as_ref()
                            .map(|f| f(idx))
                            .or_else(|| (idx == 0).then(|| weekdays_row_0.take()).flatten()),
                        render_week_row: self.render_week_row.as_ref(),
                        render_weekday: self.render_weekday.as_ref(),
                        render_day: self.render_day.as_ref(),
                        render_empty_cell: self.render_empty_cell.as_ref(),
                    },
                    grid,
                );
                let pane = match &self.render_month_container {
                    Some(f) => f(m, idx),
                    None => col(),
                }
                .key(format!("{prefix}-month-{idx}"))
                .child(heading)
                .child(grid_el);
                panes = panes.child(pane);
            }
            root = root.child(panes);
        }
        root
    }
}

pub(super) struct PickerWiring {
    lens: OptionalLens<DatePickerState>,
    on_select: Option<SelectFn<DateValue>>,
    on_select_range: Option<SelectFn<DateRange>>,
    on_range_anchor: Option<SelectFn<DateValue>>,
    on_range_cancel: Option<TxHandler>,
    on_escape: Option<TxHandler>,
    first_day_of_week: Weekday,
    constraints: DateConstraints,
    labels: Option<DateLabels>,
    prefix: Rc<str>,
    range_mode: bool,
    visible_months: usize,
}

impl PickerWiring {
    fn dispatch(&self, mut s: StateAccess<'_>, tx: &mut Tx, event: DatePickerEvent) {
        let Some(st) = (self.lens)(s.reborrow()) else { return };
        let effects = st.step_with_options(
            event,
            self.first_day_of_week,
            &self.constraints,
            self.visible_months,
        );
        for eff in effects {
            match eff {
                DatePickerEffect::FocusDate(d) => tx.focus(day_key(&self.prefix, d), true),
                DatePickerEffect::Selected(d) => {
                    if let Some(cb) = &self.on_select {
                        cb(s.reborrow(), d, tx);
                    }
                }
                DatePickerEffect::RangeAnchor(d) => {
                    tx.announce(
                        range_anchor_announcement(d, self.labels.as_ref()),
                        LiveRegion::Polite,
                    );
                    if let Some(cb) = &self.on_range_anchor {
                        cb(s.reborrow(), d, tx);
                    }
                }
                DatePickerEffect::RangeSelected(range) => {
                    tx.announce(
                        range_commit_announcement(range, self.labels.as_ref()),
                        LiveRegion::Polite,
                    );
                    if let Some(cb) = &self.on_select_range {
                        cb(s.reborrow(), range, tx);
                    }
                }
                DatePickerEffect::RangeCancelled => {
                    tx.announce(
                        range_cancelled_announcement(self.labels.as_ref()),
                        LiveRegion::Polite,
                    );
                    if let Some(cb) = &self.on_range_cancel {
                        cb.call(s.reborrow(), tx);
                    }
                }
                DatePickerEffect::Dismiss => {
                    if let Some(cb) = &self.on_escape {
                        cb.call(s.reborrow(), tx);
                    }
                }
            }
        }
    }

    fn bind_nav(&self, e: El, event: DatePickerEvent) -> El {
        let w = self.clone_wire();
        e.on_press(TxHandler::from_erased(move |s, tx| w.dispatch(s, tx, event)))
    }

    pub(super) fn bind_day(&self, mut e: El, date: DateValue, day_disabled: bool) -> El {
        let w_focus = self.clone_wire();
        e = e.on_focus_change_handler(BoolHandler::from_erased(move |s, focused, tx| {
            let ev = if focused {
                DatePickerEvent::CellFocused(date)
            } else {
                DatePickerEvent::CellBlurred(date)
            };
            w_focus.dispatch(s, tx, ev);
        }));
        let w_key = self.clone_wire();
        e = e.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
            let Some(event) = picker_key_event(ev, tx.key_direction(), date) else { return false };
            w_key.dispatch(s, tx, event);
            true
        }));
        if !day_disabled {
            if self.range_mode {
                // Pointer-move drives hover preview so stationary cursors never hijack keyboard
                // month navigation; hover-change(false) clears preview on pointer leave.
                let w_move = self.clone_wire();
                e = e.chain_on_pointer_move_local_handler(PointerHandler::from_erased(
                    move |mut s, _ev, tx| {
                        let Some(st) = (w_move.lens)(s.reborrow()) else { return };
                        if !st.range_state().is_selecting()
                            || st.range_state().hovered() == Some(date)
                        {
                            tx.live_only();
                            return;
                        }
                        w_move.dispatch(s, tx, DatePickerEvent::CellHovered(date));
                    },
                ));
                let w_hover = self.clone_wire();
                e = e.chain_on_hover_change_handler(BoolHandler::from_erased(
                    move |mut s, inside, tx| {
                        if inside {
                            tx.live_only();
                            return;
                        }
                        let Some(st) = (w_hover.lens)(s.reborrow()) else { return };
                        if st.range_state().hovered() != Some(date) {
                            tx.live_only();
                            return;
                        }
                        w_hover.dispatch(s, tx, DatePickerEvent::CellUnhovered(date));
                    },
                ));
            }
            let w_press = self.clone_wire();
            e = e.on_press(TxHandler::from_erased(move |s, tx| {
                w_press.dispatch(s, tx, DatePickerEvent::Select(date))
            }));
        }
        e
    }

    fn clone_wire(&self) -> PickerWiring {
        PickerWiring {
            lens: Rc::clone(&self.lens),
            on_select: self.on_select.clone(),
            on_select_range: self.on_select_range.clone(),
            on_range_anchor: self.on_range_anchor.clone(),
            on_range_cancel: self.on_range_cancel.clone(),
            on_escape: self.on_escape.clone(),
            first_day_of_week: self.first_day_of_week,
            constraints: self.constraints.clone(),
            labels: self.labels.clone(),
            prefix: Rc::clone(&self.prefix),
            range_mode: self.range_mode,
            visible_months: self.visible_months,
        }
    }
}
