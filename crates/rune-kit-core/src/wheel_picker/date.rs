//! Multi-column calendar [`DateWheel`] composite built on [`WheelPicker`] and [`DateValue`].

use std::collections::VecDeque;
use std::rc::Rc;

use rune::{El, StateAccess, Tx, row};

use super::handlers::{HorizontalKeyFn, wire_adjacent_column_focus};
use super::{
    DEFAULT_MAX_YEAR, DEFAULT_MIN_YEAR, WheelChrome, WheelOption, WheelPicker, WheelPickerState,
    wheel_callback_setters, wheel_chrome_setters, wheel_composite_setters,
};
use crate::{DateOrder, DateValue, Kit};

type DateLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut DateWheelState>>;
type DateCallback = Rc<dyn Fn(StateAccess<'_>, DateValue, &mut Tx)>;

const DEFAULT_DATE: DateValue = match DateValue::new(2000, 1, 1) {
    Some(d) => d,
    None => panic!("2000-01-01 is a valid civil date"),
};

const DEFAULT_MIN_DATE: DateValue = match DateValue::new(DEFAULT_MIN_YEAR, 1, 1) {
    Some(d) => d,
    None => panic!("DEFAULT_MIN_YEAR-01-01 is a valid civil date"),
};

const DEFAULT_MAX_DATE: DateValue = match DateValue::new(DEFAULT_MAX_YEAR, 12, 31) {
    Some(d) => d,
    None => panic!("DEFAULT_MAX_YEAR-12-31 is a valid civil date"),
};

fn default_min_date() -> DateValue {
    DEFAULT_MIN_DATE
}

fn default_max_date() -> DateValue {
    DEFAULT_MAX_DATE
}

fn default_date() -> DateValue {
    DEFAULT_DATE
}

/// Clamps `date` within the optional inclusive `[min, max]` bounds (swapping nothing if callers
/// pass inverted bounds; `min` takes priority over `max` only when `min > max`).
pub fn clamp_date_to_range(date: DateValue, min: Option<DateValue>, max: Option<DateValue>) -> DateValue {
    let mut out = date;
    if let Some(hi) = max
        && out > hi
    {
        out = hi;
    }
    if let Some(lo) = min
        && out < lo
    {
        out = lo;
    }
    out
}

fn resolve_bounds(min: Option<DateValue>, max: Option<DateValue>) -> (DateValue, DateValue) {
    let lo = min.unwrap_or_else(default_min_date);
    let hi = max.unwrap_or_else(default_max_date);
    if lo <= hi { (lo, hi) } else { (hi, lo) }
}

/// App-owned state for a [`DateWheel`] holding the active [`DateValue`] and its three column
/// [`WheelPickerState`]s (`year`, `month`, `day`).
#[derive(Clone, Debug, PartialEq)]
pub struct DateWheelState {
    value: DateValue,
    /// Scroll state for the year column.
    pub year: WheelPickerState,
    /// Scroll state for the month column (`0..12`).
    pub month: WheelPickerState,
    /// Scroll state for the day column (`0..days_in_month`).
    pub day: WheelPickerState,
}

impl Default for DateWheelState {
    fn default() -> Self {
        Self::new(default_date())
    }
}

impl DateWheelState {
    /// Creates a `DateWheelState` positioned at `date`.
    pub fn new(date: DateValue) -> Self {
        let mut s = Self {
            value: date,
            year: WheelPickerState::new(),
            month: WheelPickerState::at(usize::from(date.month().saturating_sub(1))),
            day: WheelPickerState::at(usize::from(date.day().saturating_sub(1))),
        };
        if date.year() >= DEFAULT_MIN_YEAR && date.year() <= DEFAULT_MAX_YEAR {
            s.year = WheelPickerState::at((date.year() - DEFAULT_MIN_YEAR) as usize);
        }
        s
    }

    /// Current validated civil date.
    pub fn value(&self) -> DateValue {
        self.value
    }

    /// Updates the date programmatically (for "Today" or "Reset" buttons), clamping to `[min, max]`
    /// and syncing all three column wheels.
    pub fn set_value(&mut self, date: DateValue, min: DateValue, max: DateValue, animated: bool) -> DateValue {
        let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
        let clamped = clamp_date_to_range(date, Some(lo), Some(hi));
        self.value = clamped;
        let year_len = (hi.year() - lo.year()).max(0) as usize + 1;
        let year_idx = (clamped.year() - lo.year()).clamp(0, (year_len - 1) as i32) as usize;
        let month_idx = usize::from(clamped.month().saturating_sub(1));
        let day_len = usize::from(DateValue::days_in_month(clamped.year(), clamped.month()));
        let day_idx = usize::from(clamped.day().saturating_sub(1));
        self.year.scroll_to_index(year_idx, year_len, false, animated);
        self.month.scroll_to_index(month_idx, 12, true, animated);
        self.day.scroll_to_index(day_idx, day_len, true, animated);
        clamped
    }

    /// Applies a new `year`, clamping Feb 29 → Feb 28 on non-leap years and clamping to `[min, max]`.
    pub fn set_year(&mut self, year: i32, min: DateValue, max: DateValue) -> DateValue {
        let next = self.value.with_year_clamped(year);
        self.set_value(next, min, max, false)
    }

    /// Applies a new `month` (`1..=12`), clamping day-of-month (e.g. Jan 31 → Feb 28/29) and
    /// clamping to `[min, max]`.
    pub fn set_month(&mut self, month: u8, min: DateValue, max: DateValue) -> DateValue {
        let next = self.value.with_month_clamped(month);
        self.set_value(next, min, max, false)
    }

    /// Applies a new `day` (`1..=31`), clamping to the current month's length and `[min, max]`.
    pub fn set_day(&mut self, day: u8, min: DateValue, max: DateValue) -> DateValue {
        let max_day = DateValue::days_in_month(self.value.year(), self.value.month());
        let clamped_day = day.clamp(1, max_day);
        let next = DateValue::new(self.value.year(), self.value.month(), clamped_day).unwrap_or(self.value);
        self.set_value(next, min, max, false)
    }

    /// Polls any active momentum/snap glides across `year`, `month`, and `day` when
    /// `momentum_poll(true)` is used, returning `Some(new_date)` if any column settled on a new
    /// clamped date.
    pub fn poll(&mut self, now: f64, min: Option<DateValue>, max: Option<DateValue>, tx: &mut Tx) -> Option<DateValue> {
        let (lo, hi) = resolve_bounds(min, max);
        let prev = self.value;
        if let Some(y_idx) = self.year.poll(now, tx) {
            let y = lo.year().saturating_add(y_idx as i32).min(hi.year());
            self.value = clamp_date_to_range(self.value.with_year_clamped(y), Some(lo), Some(hi));
        }
        if let Some(m_idx) = self.month.poll(now, tx) {
            let m = ((m_idx % 12) + 1) as u8;
            self.value = clamp_date_to_range(self.value.with_month_clamped(m), Some(lo), Some(hi));
        }
        if let Some(d_idx) = self.day.poll(now, tx) {
            let max_day = DateValue::days_in_month(self.value.year(), self.value.month());
            let d = ((d_idx as u8).saturating_add(1)).clamp(1, max_day);
            let candidate = DateValue::new(self.value.year(), self.value.month(), d).unwrap_or(self.value);
            self.value = clamp_date_to_range(candidate, Some(lo), Some(hi));
        }
        if self.value != prev {
            // Keep day wheel within new month length when year/month changed.
            let max_day = DateValue::days_in_month(self.value.year(), self.value.month());
            if !self.day.is_settling() && self.day.selected_index().is_some_and(|i| i >= usize::from(max_day)) {
                self.day.snap_to_index(usize::from(self.value.day().saturating_sub(1)));
            }
            Some(self.value)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DateCol {
    Year,
    Month,
    Day,
}

fn order_columns(order: DateOrder) -> [DateCol; 3] {
    match order {
        DateOrder::Ymd => [DateCol::Year, DateCol::Month, DateCol::Day],
        DateOrder::Mdy => [DateCol::Month, DateCol::Day, DateCol::Year],
        DateOrder::Dmy => [DateCol::Day, DateCol::Month, DateCol::Year],
    }
}

struct DateOptionCache {
    years: VecDeque<((i32, i32), Rc<[WheelOption<i32>]>)>,
    months_long: Option<Rc<[WheelOption<u8>]>>,
    months_short: Option<Rc<[WheelOption<u8>]>>,
    days: [Option<Rc<[WheelOption<u8>]>>; 4],
}

impl DateOptionCache {
    const fn new() -> Self {
        Self { years: VecDeque::new(), months_long: None, months_short: None, days: [None, None, None, None] }
    }
}

rune_core::tls::thread_local! {
    // Pure calendar-label tables (bounded: <= 8 year ranges, 2 month tables, 4 day lengths).
    static DATE_OPTIONS: std::cell::RefCell<DateOptionCache> = const { std::cell::RefCell::new(DateOptionCache::new()) };
}

pub(super) fn cached_year_options(min_year: i32, max_year: i32) -> Rc<[WheelOption<i32>]> {
    let key = (min_year, max_year);
    DATE_OPTIONS.with_borrow_mut(|cache| {
        if let Some((_, rc)) = cache.years.iter().find(|(k, _)| *k == key) {
            return Rc::clone(rc);
        }
        let built: Rc<[WheelOption<i32>]> = Rc::from(
            (min_year..=max_year)
                .map(|y| WheelOption::new(y, format!("{y:04}")))
                .collect::<Vec<_>>(),
        );
        if cache.years.len() >= 8 {
            cache.years.pop_front();
        }
        cache.years.push_back((key, Rc::clone(&built)));
        built
    })
}

fn cached_month_options(
    year: i32,
    min: DateValue,
    max: DateValue,
    custom_names: Option<&[String; 12]>,
    short: bool,
) -> Rc<[WheelOption<u8>]> {
    let all_in_range = custom_names.is_none()
        && DateValue::new(year, 1, 1).is_some_and(|first| first >= min)
        && DateValue::new(year, 12, 31).is_some_and(|last| last <= max);
    if all_in_range {
        return DATE_OPTIONS.with_borrow_mut(|cache| {
            let slot = if short { &mut cache.months_short } else { &mut cache.months_long };
            Rc::clone(slot.get_or_insert_with(|| {
                Rc::from(
                    (1u8..=12)
                        .map(|m| {
                            let label = if short { DateValue::month_short_name(m) } else { DateValue::month_name(m) };
                            WheelOption::new(m, label)
                        })
                        .collect::<Vec<_>>(),
                )
            }))
        });
    }
    Rc::from(build_month_options(year, min, max, custom_names, short))
}

fn cached_day_options(year: i32, month: u8, min: DateValue, max: DateValue) -> Rc<[WheelOption<u8>]> {
    let count = DateValue::days_in_month(year, month);
    let all_in_range = (28..=31).contains(&count)
        && DateValue::new(year, month, 1).is_some_and(|first| first >= min)
        && DateValue::new(year, month, count).is_some_and(|last| last <= max);
    if all_in_range {
        let idx = usize::from(count - 28);
        return DATE_OPTIONS.with_borrow_mut(|cache| {
            Rc::clone(cache.days[idx].get_or_insert_with(|| {
                Rc::from(
                    (1u8..=count)
                        .map(|d| WheelOption::new(d, super::format_two_digits(d)))
                        .collect::<Vec<_>>(),
                )
            }))
        });
    }
    Rc::from(build_day_options(year, month, min, max))
}

/// Builds the 12 month options, marking months completely outside `[min, max]` disabled.
pub(crate) fn build_month_options(
    year: i32,
    min: DateValue,
    max: DateValue,
    custom_names: Option<&[String; 12]>,
    short: bool,
) -> Vec<WheelOption<u8>> {
    (1u8..=12)
        .map(|m| {
            let label = if let Some(names) = custom_names {
                names[usize::from(m - 1)].clone()
            } else if short {
                DateValue::month_short_name(m).to_owned()
            } else {
                DateValue::month_name(m).to_owned()
            };
            let first = DateValue::new(year, m, 1);
            let last = DateValue::new(year, m, DateValue::days_in_month(year, m));
            let out_of_range = match (first, last) {
                (Some(f), Some(l)) => l < min || f > max,
                _ => true,
            };
            WheelOption::new(m, label).disabled(out_of_range)
        })
        .collect()
}

/// Builds the day-of-month options (`1..=days_in_month(year, month)`), marking days outside
/// `[min, max]` disabled.
pub(crate) fn build_day_options(year: i32, month: u8, min: DateValue, max: DateValue) -> Vec<WheelOption<u8>> {
    let count = DateValue::days_in_month(year, month);
    (1u8..=count)
        .map(|d| {
            let out_of_range = DateValue::new(year, month, d).is_none_or(|dt| dt < min || dt > max);
            WheelOption::new(d, super::format_two_digits(d)).disabled(out_of_range)
        })
        .collect()
}

/// Three-column touch date wheel (year / month / day) backed by [`DateValue`] and [`DateOrder`].
///
/// Automatically clamps day-of-month across leap years and shorter months (`2024-02-29` →
/// `2025-02-28`, `2024-01-31` → `2024-02-29`, `2025-01-31` → `2025-02-28`), disables months and
/// days outside `range`, loops months and days by default while clamping years, and supports
/// `Left`/`Right` keyboard focus movement across columns.
pub struct DateWheel<'a> {
    state: &'a DateWheelState,
    key: String,
    order: DateOrder,
    min: Option<DateValue>,
    max: Option<DateValue>,
    month_names: Option<[String; 12]>,
    short_months: bool,
    loop_years: bool,
    loop_months: bool,
    loop_days: bool,
    gap: f32,
    chrome: WheelChrome,
    label: String,
    year_label: String,
    month_label: String,
    day_label: String,
    lens: Option<DateLens>,
    on_change: Option<DateCallback>,
}

impl<'a> DateWheel<'a> {
    /// Creates a date wheel bound visually to `state`.
    pub fn new(state: &'a DateWheelState) -> Self {
        Self {
            state,
            key: "date-wheel".to_owned(),
            order: DateOrder::Ymd,
            min: None,
            max: None,
            month_names: None,
            short_months: false,
            loop_years: false,
            loop_months: true,
            loop_days: true,
            gap: 8.0,
            chrome: WheelChrome::default(),
            label: "Date".to_owned(),
            year_label: "Year".to_owned(),
            month_label: "Month".to_owned(),
            day_label: "Day".to_owned(),
            lens: None,
            on_change: None,
        }
    }

    /// Sets the column display order (`Ymd`, `Mdy`, or `Dmy`). Default [`DateOrder::Ymd`].
    pub fn order(mut self, order: DateOrder) -> Self {
        self.order = order;
        self
    }

    /// Derives the column display order from a BCP 47 or POSIX locale tag via
    /// [`DateOrder::from_locale`].
    pub fn locale(mut self, locale: &str) -> Self {
        self.order = DateOrder::from_locale(locale);
        self
    }

    /// Overrides the 12 month display names (for localization).
    pub fn month_names(mut self, names: [String; 12]) -> Self {
        self.month_names = Some(names);
        self
    }

    /// Uses abbreviated English month names (`"Jan"`..`"Dec"`) when `month_names` is unset.
    pub fn short_months(mut self, short: bool) -> Self {
        self.short_months = short;
        self
    }

    /// Whether the year wheel loops (default `false`).
    pub fn loop_years(mut self, looping: bool) -> Self {
        self.loop_years = looping;
        self
    }

    /// Whether the month wheel loops (default `true`).
    pub fn loop_months(mut self, looping: bool) -> Self {
        self.loop_months = looping;
        self
    }

    /// Whether the day wheel loops (default `true`).
    pub fn loop_days(mut self, looping: bool) -> Self {
        self.loop_days = looping;
        self
    }

    wheel_chrome_setters!(
        chrome;
        /// Forces a visual state for galleries and stories.
        ;
        /// Disables all three date wheel columns.
    );

    wheel_composite_setters!(
        value: DateValue;
        min_doc:
            /// Sets the inclusive minimum selectable date (default `1900-01-01`).
        ;
        max_doc:
            /// Sets the inclusive maximum selectable date (default `2100-12-31`).
        ;
        range_doc:
            /// Sets both inclusive minimum and maximum selectable dates.
        ;
        nonblank: [
            /// Sets the key prefix (`"{key}-year"`, `"{key}-month"`, `"{key}-day"`).
            key,
            /// Accessible name for the outer `role="group"` container (default `"Date"`).
            label,
            year_label,
            month_label,
            day_label,
        ]
    );

    wheel_callback_setters!(
        state: DateWheelState,
        value: DateValue;
        edit_doc:
            /// Binds this date wheel to its app-owned [`DateWheelState`].
        ;
        change_doc:
            /// Called when the validated [`DateValue`] changes.
        ;
    );

    #[allow(clippy::too_many_arguments)]
    fn build_column<T: Clone + PartialEq + 'static>(
        &self,
        k: &Kit,
        col_state: &WheelPickerState,
        items: Rc<[WheelOption<T>]>,
        key: String,
        value: T,
        label: String,
        looping: bool,
        tabular_nums: bool,
        horiz: HorizontalKeyFn,
        project: impl for<'s> Fn(&'s mut DateWheelState) -> &'s mut WheelPickerState + 'static,
        apply_state: impl Fn(&mut DateWheelState, T) -> DateValue + 'static,
        fallback: impl Fn(T) -> DateValue + 'static,
    ) -> El {
        let mut w = self
            .chrome
            .apply_to_picker(WheelPicker::shared(col_state, items))
            .key(key)
            .value(Some(value))
            .label(label)
            .looping(looping)
            .tabular_nums(tabular_nums)
            .on_horizontal_key(horiz);
        if let Some(lens) = &self.lens {
            let l = Rc::clone(lens);
            w = w.on_edit_erased(Rc::new(move |s| l(s).map(&project)));
        }
        let (lens_cb, on_ch) = (self.lens.clone(), self.on_change.clone());
        w = w.on_change_erased(Rc::new(move |mut s, v: T, tx| {
            let next = if let Some(l) = &lens_cb
                && let Some(st) = l(s.reborrow())
            {
                apply_state(st, v)
            } else {
                fallback(v)
            };
            if let Some(cb) = &on_ch {
                cb(s, next, tx);
            }
        }));
        w.build(k)
    }

    /// Builds the three-column date wheel element.
    pub fn build(self, k: &Kit) -> El {
        let (min_d, max_d) = resolve_bounds(self.min, self.max);
        let cur = clamp_date_to_range(self.state.value(), Some(min_d), Some(max_d));

        let years = cached_year_options(min_d.year(), max_d.year());
        let months = cached_month_options(cur.year(), min_d, max_d, self.month_names.as_ref(), self.short_months);
        let days = cached_day_options(cur.year(), cur.month(), min_d, max_d);

        let cols = order_columns(self.order);
        let col_keys: [String; 3] = cols.map(|c| match c {
            DateCol::Year => [self.key.as_str(), "-year"].concat(),
            DateCol::Month => [self.key.as_str(), "-month"].concat(),
            DateCol::Day => [self.key.as_str(), "-day"].concat(),
        });

        let mut children = Vec::with_capacity(3);
        for (pos, col_kind) in cols.into_iter().enumerate() {
            let horiz = wire_adjacent_column_focus(&col_keys, pos);
            let key = col_keys[pos].clone();
            let child = match col_kind {
                DateCol::Year => self.build_column(
                    k,
                    &self.state.year,
                    years.clone(),
                    key,
                    cur.year(),
                    self.year_label.clone(),
                    self.loop_years,
                    true,
                    horiz,
                    |st| &mut st.year,
                    move |st, y| st.set_year(y, min_d, max_d),
                    move |y| clamp_date_to_range(cur.with_year_clamped(y), Some(min_d), Some(max_d)),
                ),
                DateCol::Month => self.build_column(
                    k,
                    &self.state.month,
                    months.clone(),
                    key,
                    cur.month(),
                    self.month_label.clone(),
                    self.loop_months,
                    false,
                    horiz,
                    |st| &mut st.month,
                    move |st, m| st.set_month(m, min_d, max_d),
                    move |m| clamp_date_to_range(cur.with_month_clamped(m), Some(min_d), Some(max_d)),
                ),
                DateCol::Day => self.build_column(
                    k,
                    &self.state.day,
                    days.clone(),
                    key,
                    cur.day(),
                    self.day_label.clone(),
                    self.loop_days,
                    true,
                    horiz,
                    |st| &mut st.day,
                    move |st, d| st.set_day(d, min_d, max_d),
                    move |d| {
                        let c = DateValue::new(cur.year(), cur.month(), d).unwrap_or(cur);
                        clamp_date_to_range(c, Some(min_d), Some(max_d))
                    },
                ),
            };
            children.push(child);
        }

        row().key(self.key).role("group").label(self.label).gap(self.gap).items_center().children(children)
    }
}
