//! Multi-column clock [`TimeWheel`] composite built on [`WheelPicker`], [`TimeValue`], and
//! [`HourCycle`].

use std::collections::VecDeque;
use std::rc::Rc;

use rune::{El, StateAccess, Tx, row, text};

use super::handlers::{HorizontalKeyFn, wire_adjacent_column_focus};
use super::{
    WheelChrome, WheelOption, WheelPicker, WheelPickerState, tabular, wheel_callback_setters, wheel_chrome_setters,
    wheel_composite_setters,
};
use crate::{HourCycle, Kit, State, TimeValue, nonblank};

type TimeLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut TimeWheelState>>;
type TimeCallback = Rc<dyn Fn(StateAccess<'_>, TimeValue, &mut Tx)>;

/// Clamps `step` into the valid minute increment range `1..=59` (`0` maps to `1`).
pub const fn normalize_minute_step(step: u8) -> u8 {
    match step {
        0 => 1,
        60.. => 59,
        s => s,
    }
}

struct TimeOptionCache {
    hours_24: Option<Rc<[WheelOption<u8>]>>,
    hours_12: Option<Rc<[WheelOption<u8>]>>,
    minutes: VecDeque<(u8, Rc<[WheelOption<u8>]>)>,
}

impl TimeOptionCache {
    const fn new() -> Self {
        Self { hours_24: None, hours_12: None, minutes: VecDeque::new() }
    }
}

rune_core::tls::thread_local! {
    // Pure clock-label tables (2 hour tables + up to 16 minute step increments).
    static TIME_OPTIONS: std::cell::RefCell<TimeOptionCache> = const { std::cell::RefCell::new(TimeOptionCache::new()) };
}

fn cached_hours_24() -> Rc<[WheelOption<u8>]> {
    TIME_OPTIONS.with_borrow_mut(|cache| {
        Rc::clone(cache.hours_24.get_or_insert_with(|| {
            Rc::from((0u8..24).map(|h| WheelOption::new(h, super::format_two_digits(h))).collect::<Vec<_>>())
        }))
    })
}

fn cached_hours_12() -> Rc<[WheelOption<u8>]> {
    TIME_OPTIONS.with_borrow_mut(|cache| {
        Rc::clone(cache.hours_12.get_or_insert_with(|| {
            Rc::from((1u8..=12).map(|h| WheelOption::new(h, super::format_two_digits(h))).collect::<Vec<_>>())
        }))
    })
}

pub(super) fn cached_minutes(step: u8) -> Rc<[WheelOption<u8>]> {
    let step = normalize_minute_step(step);
    TIME_OPTIONS.with_borrow_mut(|cache| {
        if let Some((_, rc)) = cache.minutes.iter().find(|(s, _)| *s == step) {
            return Rc::clone(rc);
        }
        let built: Rc<[WheelOption<u8>]> = Rc::from(minute_options(step));
        if cache.minutes.len() >= 16 {
            cache.minutes.pop_front();
        }
        cache.minutes.push_back((step, Rc::clone(&built)));
        built
    })
}

/// Builds the minute wheel options for `step` (`0, step, 2*step, ... < 60`).
pub fn minute_options(step: u8) -> Vec<WheelOption<u8>> {
    let step = usize::from(normalize_minute_step(step));
    (0u8..60).step_by(step).map(|m| WheelOption::new(m, super::format_two_digits(m))).collect()
}

/// Snaps `minute` (`0..=59`) to the nearest valid option index and minute value on the `step`
/// grid (`0, step, 2*step, ... < 60`). Exact ties resolve downward for determinism.
pub fn snap_minute_step(minute: u8, step: u8) -> (usize, u8) {
    let step = normalize_minute_step(step);
    let clamped = minute.min(59);
    // `min_by_key` keeps the first of equal minima, so exact ties resolve downward.
    (0..usize::from(59 / step) + 1)
        .map(|i| (i, (i as u8).saturating_mul(step)))
        .min_by_key(|&(_, v)| v.abs_diff(clamped))
        .unwrap_or((0, 0))
}

fn clamp_time(t: TimeValue, min: Option<TimeValue>, max: Option<TimeValue>) -> TimeValue {
    let t = max.map_or(t, |hi| t.min(hi));
    min.map_or(t, |lo| t.max(lo))
}

fn resolve_time_bounds(min: Option<TimeValue>, max: Option<TimeValue>) -> (Option<TimeValue>, Option<TimeValue>) {
    match (min, max) {
        (Some(lo), Some(hi)) if lo > hi => (Some(hi), Some(lo)),
        other => other,
    }
}

fn span_out_of_range(
    first: Option<TimeValue>,
    last: Option<TimeValue>,
    min_t: Option<TimeValue>,
    max_t: Option<TimeValue>,
) -> bool {
    match (first, last) {
        (Some(f), Some(l)) => min_t.is_some_and(|lo| l < lo) || max_t.is_some_and(|hi| f > hi),
        _ => true,
    }
}

/// App-owned state for a [`TimeWheel`] storing the canonical 24-hour [`TimeValue`] plus scroll
/// state for its `hour`, `minute`, and `period` (AM/PM) columns.
#[derive(Clone, Debug, PartialEq)]
pub struct TimeWheelState {
    value: TimeValue,
    /// Scroll state for the hour column (`0..24` in H24, `0..12` for `1..=12` in H12).
    pub hour: WheelPickerState,
    /// Scroll state for the minute column (`0..minute_options(step).len()`).
    pub minute: WheelPickerState,
    /// Scroll state for the AM/PM column (`0 = AM`, `1 = PM`).
    pub period: WheelPickerState,
}

impl Default for TimeWheelState {
    fn default() -> Self {
        Self::new(TimeValue::MIDNIGHT)
    }
}

impl TimeWheelState {
    /// Creates a `TimeWheelState` positioned at `time` (defaults to 24-hour offset alignment;
    /// switching [`TimeWheel::hour_cycle`] preserves `time` automatically).
    pub fn new(time: TimeValue) -> Self {
        Self {
            value: time,
            hour: WheelPickerState::at(usize::from(time.hour())),
            minute: WheelPickerState::at(usize::from(time.minute())),
            period: WheelPickerState::at(usize::from(time.is_pm())),
        }
    }

    /// Current canonical 24-hour wall-clock time.
    pub fn value(&self) -> TimeValue {
        self.value
    }

    /// Updates `time` programmatically and aligns every wheel column for `cycle` and `minute_step`.
    pub fn set_value(&mut self, time: TimeValue, cycle: HourCycle, minute_step: u8, animated: bool) -> TimeValue {
        let step = normalize_minute_step(minute_step);
        self.value = time;
        let (h_idx, h_len) = match cycle {
            HourCycle::H24 => (usize::from(time.hour()), 24),
            HourCycle::H12 => {
                let (h12, _) = time.hour12();
                (usize::from(h12.saturating_sub(1)), 12)
            }
        };
        let (m_idx, _) = snap_minute_step(time.minute(), step);
        let m_len = ((59 / step) as usize) + 1;
        let p_idx = usize::from(time.is_pm());
        self.hour.scroll_to_index(h_idx, h_len, true, animated);
        self.minute.scroll_to_index(m_idx, m_len, true, animated);
        self.period.scroll_to_index(p_idx, 2, false, animated);
        self.value
    }

    /// Sets the 24-hour hour (`0..=23`), preserving minute and second.
    pub fn set_hour_24(&mut self, hour: u8) -> TimeValue {
        let h = hour.min(23);
        self.value = self.value.with_hour(h).unwrap_or(self.value);
        self.hour.snap_to_index(usize::from(h));
        self.period.snap_to_index(usize::from(self.value.is_pm()));
        self.value
    }

    /// Sets the 12-hour clock hour (`1..=12`), preserving AM/PM, minute, and second.
    pub fn set_hour_12(&mut self, hour12: u8) -> TimeValue {
        let h12 = hour12.clamp(1, 12);
        let pm = self.value.is_pm();
        self.value = self.value.with_hour12(h12, pm).unwrap_or(self.value);
        self.hour.snap_to_index(usize::from(h12 - 1));
        self.value
    }

    /// Sets `minute` (`0..=59`), optionally rolling the hour forward/backward when wrapping
    /// between the last step and `0` (`rollover_hour == true`).
    pub fn set_minute_with_rollover(
        &mut self,
        new_minute: u8,
        minute_step: u8,
        rollover_hour: bool,
        cycle: HourCycle,
    ) -> TimeValue {
        let step = normalize_minute_step(minute_step);
        let (_, prev_m) = snap_minute_step(self.value.minute(), step);
        let (new_idx, snapped_m) = snap_minute_step(new_minute, step);
        let last_m = (59 / step) * step;

        let mut hour = self.value.hour();
        if rollover_hour && last_m > 0 {
            if prev_m == last_m && snapped_m == 0 {
                hour = (hour + 1) % 24;
            } else if prev_m == 0 && snapped_m == last_m {
                hour = (hour + 23) % 24;
            }
        }
        self.value = TimeValue::new(hour, snapped_m, self.value.second()).unwrap_or(self.value);
        self.minute.snap_to_index(new_idx);
        let h_idx = match cycle {
            HourCycle::H24 => usize::from(self.value.hour()),
            HourCycle::H12 => usize::from(self.value.hour12().0 - 1),
        };
        self.hour.snap_to_index(h_idx);
        self.period.snap_to_index(usize::from(self.value.is_pm()));
        self.value
    }

    /// Steps minutes by `delta_steps` increments of `minute_step`, rolling the hour (and 12h
    /// AM/PM period) across midnight when `rollover_hour` is `true`, or wrapping strictly inside
    /// `0..60` when `false`.
    pub fn step_minute_with_rollover(
        &mut self,
        delta_steps: i32,
        minute_step: u8,
        rollover_hour: bool,
        cycle: HourCycle,
    ) -> TimeValue {
        let step = normalize_minute_step(minute_step);
        let count = ((59 / step) as i64) + 1;
        let (cur_idx, _) = snap_minute_step(self.value.minute(), step);
        let total = cur_idx as i64 + i64::from(delta_steps);
        let hour_carry = if rollover_hour { total.div_euclid(count) } else { 0 };
        let next_idx = total.rem_euclid(count) as usize;
        let next_m = (next_idx as u8).saturating_mul(step);
        let next_h = (i64::from(self.value.hour()) + hour_carry).rem_euclid(24) as u8;
        let next = TimeValue::new(next_h, next_m, self.value.second()).unwrap_or(self.value);
        self.set_value(next, cycle, step, false)
    }

    /// Sets the AM (`false`) / PM (`true`) period, keeping the 12-hour clock hour intact.
    pub fn set_pm(&mut self, pm: bool) -> TimeValue {
        self.value = self.value.with_pm(pm);
        self.period.snap_to_index(usize::from(pm));
        self.value
    }

    /// Polls active momentum/snap glides across hour, minute, and period columns when
    /// `momentum_poll(true)` is used. Returns `Some(new_time)` if any column settled on a change.
    pub fn poll(
        &mut self,
        now: f64,
        cycle: HourCycle,
        minute_step: u8,
        min: Option<TimeValue>,
        max: Option<TimeValue>,
        tx: &mut Tx,
    ) -> Option<TimeValue> {
        let (lo, hi) = resolve_time_bounds(min, max);
        let step = normalize_minute_step(minute_step);
        let prev = self.value;
        if let Some(h_idx) = self.hour.poll(now, tx) {
            match cycle {
                HourCycle::H24 => {
                    let h = (h_idx % 24) as u8;
                    self.value = self.value.with_hour(h).unwrap_or(self.value);
                }
                HourCycle::H12 => {
                    let h12 = ((h_idx % 12) + 1) as u8;
                    self.value = self.value.with_hour12(h12, self.value.is_pm()).unwrap_or(self.value);
                }
            }
        }
        if let Some(m_idx) = self.minute.poll(now, tx) {
            let count = ((59 / step) as usize) + 1;
            let m = ((m_idx % count) as u8).saturating_mul(step).min(59);
            self.value = self.value.with_minute(m).unwrap_or(self.value);
        }
        if cycle == HourCycle::H12
            && let Some(p_idx) = self.period.poll(now, tx)
        {
            self.value = self.value.with_pm(p_idx != 0);
        }
        self.value = clamp_time(self.value, lo, hi);
        (self.value != prev).then_some(self.value)
    }
}

/// Touch time wheel (`HH : MM` in 24-hour mode, `HH : MM  AM/PM` in 12-hour mode) backed by
/// [`TimeValue`] and [`HourCycle`].
///
/// Supports arbitrary `minute_step` (`1..=59`), optional hour rollover when wrapping minutes past
/// `59 ↔ 0`, inclusive `min`/`max`/`range` clamping with disabled out-of-range options, `Left`/
/// `Right` column focus navigation, and AccessKit `spinbutton` / `listbox` roles.
pub struct TimeWheel<'a> {
    state: &'a TimeWheelState,
    key: String,
    hour_cycle: Option<HourCycle>,
    locale_cycle: Option<HourCycle>,
    minute_step: u8,
    minute_rollover: bool,
    am_label: String,
    pm_label: String,
    min: Option<TimeValue>,
    max: Option<TimeValue>,
    loop_hours: bool,
    loop_minutes: bool,
    show_separator: bool,
    gap: f32,
    chrome: WheelChrome,
    label: String,
    hour_label: String,
    minute_label: String,
    period_label: String,
    lens: Option<TimeLens>,
    on_change: Option<TimeCallback>,
}

impl<'a> TimeWheel<'a> {
    /// Creates a time wheel bound visually to `state` (defaults to [`HourCycle::H24`] and
    /// `minute_step = 1`).
    pub fn new(state: &'a TimeWheelState) -> Self {
        Self {
            state,
            key: "time-wheel".to_owned(),
            hour_cycle: None,
            locale_cycle: None,
            minute_step: 1,
            minute_rollover: false,
            am_label: "AM".to_owned(),
            pm_label: "PM".to_owned(),
            min: None,
            max: None,
            loop_hours: true,
            loop_minutes: true,
            show_separator: true,
            gap: 6.0,
            chrome: WheelChrome::default(),
            label: "Time".to_owned(),
            hour_label: "Hour".to_owned(),
            minute_label: "Minute".to_owned(),
            period_label: "Period".to_owned(),
            lens: None,
            on_change: None,
        }
    }

    /// Sets 24-hour (`H24`) or 12-hour AM/PM (`H12`) mode. When unset, follows
    /// [`Kit::hour_cycle`] ([`rune::Cx::system_hour_cycle`] via [`crate::KitCx::kit`]).
    pub fn hour_cycle(mut self, cycle: HourCycle) -> Self {
        self.hour_cycle = Some(cycle);
        self
    }

    /// Shorthand for selecting 12-hour (`true`) vs 24-hour (`false`) mode.
    pub fn hour_12(mut self, use_12_hour: bool) -> Self {
        self.hour_cycle = Some(if use_12_hour { HourCycle::H12 } else { HourCycle::H24 });
        self
    }

    /// Derives the 12-hour vs. 24-hour clock cycle from a BCP 47 or POSIX locale tag (honoring
    /// `-u-hc-*`). Explicit [`Self::hour_cycle`] / [`Self::hour_12`] calls take precedence
    /// regardless of call order.
    pub fn locale(mut self, locale: &str) -> Self {
        self.locale_cycle = rune::hour_cycle::from_locale_tag(locale);
        self
    }

    /// Sets the minute increment (`1..=59`, default `1`).
    pub fn minute_step(mut self, step: u8) -> Self {
        self.minute_step = normalize_minute_step(step);
        self
    }

    /// When `true`, wrapping minutes between the final step and `00` rolls the hour (and AM/PM
    /// period in 12-hour mode) forward or backward. Default `false`.
    pub fn minute_rollover(mut self, enabled: bool) -> Self {
        self.minute_rollover = enabled;
        self
    }

    /// Customizes the AM / PM display labels (for localization).
    pub fn period_labels(mut self, am: impl Into<String>, pm: impl Into<String>) -> Self {
        if let Some(a) = nonblank(am) {
            self.am_label = a;
        }
        if let Some(p) = nonblank(pm) {
            self.pm_label = p;
        }
        self
    }

    pub fn loop_hours(mut self, looping: bool) -> Self {
        self.loop_hours = looping;
        self
    }

    pub fn loop_minutes(mut self, looping: bool) -> Self {
        self.loop_minutes = looping;
        self
    }

    /// Shows or hides the centered `:` separator between hours and minutes (default `true`).
    pub fn show_separator(mut self, show: bool) -> Self {
        self.show_separator = show;
        self
    }

    wheel_chrome_setters!(
        chrome;
        /// Forces a visual state for galleries and stories.
        ;
        /// Disables all time wheel columns.
    );

    wheel_composite_setters!(
        value: TimeValue;
        min_doc:
            /// Sets the inclusive minimum selectable time.
        ;
        max_doc:
            /// Sets the inclusive maximum selectable time.
        ;
        range_doc:
            /// Sets both inclusive minimum and maximum selectable times.
        ;
        nonblank: [
            /// Sets the key prefix (`"{key}-hour"`, `"{key}-minute"`, `"{key}-period"`).
            key,
            /// Accessible name for the outer `role="group"` container (default `"Time"`).
            label,
            hour_label,
            minute_label,
            period_label,
        ]
    );

    wheel_callback_setters!(
        state: TimeWheelState,
        value: TimeValue;
        edit_doc:
            /// Binds this time wheel to its app-owned [`TimeWheelState`].
        ;
        change_doc:
            /// Called when the validated [`TimeValue`] changes.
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
        project: impl for<'s> Fn(&'s mut TimeWheelState) -> &'s mut WheelPickerState + 'static,
        apply_state: impl Fn(&mut TimeWheelState, T) -> TimeValue + 'static,
        fallback: impl Fn(T) -> TimeValue + 'static,
    ) -> El {
        let (min_t, max_t) = resolve_time_bounds(self.min, self.max);
        let cycle = self.hour_cycle.or(self.locale_cycle).unwrap_or_else(|| k.hour_cycle());
        let step = normalize_minute_step(self.minute_step);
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
                let raw = apply_state(st, v);
                let clamped = clamp_time(raw, min_t, max_t);
                if clamped != raw { st.set_value(clamped, cycle, step, false) } else { clamped }
            } else {
                clamp_time(fallback(v), min_t, max_t)
            };
            if let Some(cb) = &on_ch {
                cb(s, next, tx);
            }
        }));
        w.build(k)
    }

    /// Builds the time wheel element.
    pub fn build(self, k: &Kit) -> El {
        let (min_t, max_t) = resolve_time_bounds(self.min, self.max);
        let cur = clamp_time(self.state.value(), min_t, max_t);
        let step = normalize_minute_step(self.minute_step);
        let cycle = self.hour_cycle.or(self.locale_cycle).unwrap_or_else(|| k.hour_cycle());
        let rollover = self.minute_rollover;
        let (cur_h12, cur_pm) = cur.hour12();
        let (_, cur_m_snapped) = snap_minute_step(cur.minute(), step);

        let cols: &[&str] = if cycle == HourCycle::H12 { &["hour", "minute", "period"] } else { &["hour", "minute"] };
        let col_keys: Vec<String> = cols.iter().map(|c| format!("{}-{c}", self.key)).collect();

        let unbounded = min_t.is_none() && max_t.is_none();
        let hours: Rc<[WheelOption<u8>]> = match cycle {
            HourCycle::H24 if unbounded => cached_hours_24(),
            HourCycle::H12 if unbounded => cached_hours_12(),
            HourCycle::H24 => Rc::from(
                (0u8..24)
                    .map(|h| {
                        let disabled =
                            span_out_of_range(TimeValue::new(h, 0, 0), TimeValue::new(h, 59, 59), min_t, max_t);
                        WheelOption::new(h, super::format_two_digits(h)).disabled(disabled)
                    })
                    .collect::<Vec<_>>(),
            ),
            HourCycle::H12 => Rc::from(
                (1u8..=12)
                    .map(|h12| {
                        let h24 = TimeValue::MIDNIGHT.with_hour12(h12, cur_pm).map_or(0, TimeValue::hour);
                        let disabled =
                            span_out_of_range(TimeValue::new(h24, 0, 0), TimeValue::new(h24, 59, 59), min_t, max_t);
                        WheelOption::new(h12, super::format_two_digits(h12)).disabled(disabled)
                    })
                    .collect::<Vec<_>>(),
            ),
        };

        let minutes: Rc<[WheelOption<u8>]> = if unbounded
            || !span_out_of_range(
                TimeValue::new(cur.hour(), 0, 0),
                TimeValue::new(cur.hour(), 0, 59),
                min_t,
                max_t,
            ) && !span_out_of_range(
                TimeValue::new(cur.hour(), 59, 0),
                TimeValue::new(cur.hour(), 59, 59),
                min_t,
                max_t,
            )
        {
            cached_minutes(step)
        } else {
            Rc::from(
                minute_options(step)
                    .into_iter()
                    .map(|opt| {
                        let m = opt.value;
                        let disabled = span_out_of_range(
                            TimeValue::new(cur.hour(), m, 0),
                            TimeValue::new(cur.hour(), m, 59),
                            min_t,
                            max_t,
                        );
                        opt.disabled(disabled)
                    })
                    .collect::<Vec<_>>(),
            )
        };

        let h_el = self.build_column(
            k,
            &self.state.hour,
            hours,
            col_keys[0].clone(),
            if cycle == HourCycle::H12 { cur_h12 } else { cur.hour() },
            self.hour_label.clone(),
            self.loop_hours,
            true,
            wire_adjacent_column_focus(&col_keys, 0),
            |st| &mut st.hour,
            move |st, h| match cycle {
                HourCycle::H24 => st.set_hour_24(h),
                HourCycle::H12 => st.set_hour_12(h),
            },
            move |h| match cycle {
                HourCycle::H24 => cur.with_hour(h).unwrap_or(cur),
                HourCycle::H12 => cur.with_hour12(h, cur_pm).unwrap_or(cur),
            },
        );

        let m_el = self.build_column(
            k,
            &self.state.minute,
            minutes,
            col_keys[1].clone(),
            cur_m_snapped,
            self.minute_label.clone(),
            self.loop_minutes,
            true,
            wire_adjacent_column_focus(&col_keys, 1),
            |st| &mut st.minute,
            move |st, m| st.set_minute_with_rollover(m, step, rollover, cycle),
            move |m| cur.with_minute(m).unwrap_or(cur),
        );

        let p_el = (cycle == HourCycle::H12).then(|| {
            let am_disabled = min_t.is_some_and(|lo| TimeValue::NOON <= lo);
            let pm_disabled = max_t.is_some_and(|hi| hi < TimeValue::NOON);
            let periods: Rc<[WheelOption<bool>]> = Rc::from([
                WheelOption::new(false, self.am_label.clone()).disabled(am_disabled),
                WheelOption::new(true, self.pm_label.clone()).disabled(pm_disabled),
            ]);
            self.build_column(
                k,
                &self.state.period,
                periods,
                col_keys[2].clone(),
                cur_pm,
                self.period_label.clone(),
                false,
                false,
                wire_adjacent_column_focus(&col_keys, 2),
                |st| &mut st.period,
                TimeWheelState::set_pm,
                move |pm| cur.with_pm(pm),
            )
        });

        let mut container =
            row().key(self.key).role("group").label(self.label).gap(self.gap).items_center().child(h_el);

        if self.show_separator {
            let sep_color = if self.chrome.visual_state == State::Disabled { k.c.text_faint } else { k.c.text_muted };
            container = container
                .child(text(":").font(tabular(k.ty.body_medium)).color(sep_color).unselectable().a11y_hidden());
        }

        container = container.child(m_el);
        if let Some(p) = p_el {
            container = container.child(p);
        }

        container
    }
}
