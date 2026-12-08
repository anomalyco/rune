//! Multi-column clock [`TimeWheel`] composite built on [`WheelPicker`], [`TimeValue`], and
//! [`HourCycle`].

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{Color, El, StateAccess, Tx, row, text};

use super::{
    DEFAULT_ITEM_HEIGHT, DEFAULT_VISIBLE_COUNT, WheelIndicatorStyle, WheelOption, WheelPicker,
    WheelPickerState, WheelRole, sanitize_item_height, sanitize_visible_count, tabular,
};
use crate::{HourCycle, Kit, State, TimeValue, nonblank};

type TimeLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut TimeWheelState>>;
type TimeCallback = Rc<dyn Fn(StateAccess<'_>, TimeValue, &mut Tx)>;

/// Clamps `step` into the valid minute increment range `1..=59` (`0` maps to `1`).
pub const fn normalize_minute_step(step: u8) -> u8 {
    if step == 0 {
        1
    } else if step > 59 {
        59
    } else {
        step
    }
}

/// Builds the minute wheel options for `step` (`0, step, 2*step, ... < 60`).
pub fn minute_options(step: u8) -> Vec<WheelOption<u8>> {
    let step = normalize_minute_step(step);
    let mut out = Vec::new();
    let mut m: u16 = 0;
    while m < 60 {
        let mv = m as u8;
        out.push(WheelOption::new(mv, format!("{mv:02}")));
        m += u16::from(step);
    }
    out
}

/// Snaps `minute` (`0..=59`) to the nearest valid option index and minute value on the `step`
/// grid (`0, step, 2*step, ... < 60`). Exact ties resolve downward for determinism.
pub fn snap_minute_step(minute: u8, step: u8) -> (usize, u8) {
    let step = normalize_minute_step(step);
    let clamped = minute.min(59);
    let count = ((59 / step) as usize) + 1;
    let mut best_idx = 0usize;
    let mut best_val = 0u8;
    let mut best_dist = u8::MAX;
    for i in 0..count {
        let v = (i as u8).saturating_mul(step);
        let dist = v.abs_diff(clamped);
        if dist < best_dist {
            best_dist = dist;
            best_idx = i;
            best_val = v;
        }
    }
    (best_idx, best_val)
}

fn clamp_time(t: TimeValue, min: Option<TimeValue>, max: Option<TimeValue>) -> TimeValue {
    let mut out = t;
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

fn resolve_time_bounds(
    min: Option<TimeValue>,
    max: Option<TimeValue>,
) -> (Option<TimeValue>, Option<TimeValue>) {
    match (min, max) {
        (Some(lo), Some(hi)) if lo > hi => (Some(hi), Some(lo)),
        other => other,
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
    pub fn set_value(
        &mut self,
        time: TimeValue,
        cycle: HourCycle,
        minute_step: u8,
        animated: bool,
    ) -> TimeValue {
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
    hour_cycle: HourCycle,
    minute_step: u8,
    minute_rollover: bool,
    am_label: String,
    pm_label: String,
    min: Option<TimeValue>,
    max: Option<TimeValue>,
    loop_hours: bool,
    loop_minutes: bool,
    show_separator: bool,
    item_height: f32,
    visible_count: usize,
    gap: f32,
    haptics: bool,
    tilt: bool,
    fade: bool,
    fade_surface: Option<Color>,
    indicator: WheelIndicatorStyle,
    momentum_poll: bool,
    reduced_motion: bool,
    role: WheelRole,
    label: String,
    hour_label: String,
    minute_label: String,
    period_label: String,
    visual_state: State,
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
            hour_cycle: HourCycle::H24,
            minute_step: 1,
            minute_rollover: false,
            am_label: "AM".to_owned(),
            pm_label: "PM".to_owned(),
            min: None,
            max: None,
            loop_hours: true,
            loop_minutes: true,
            show_separator: true,
            item_height: DEFAULT_ITEM_HEIGHT,
            visible_count: DEFAULT_VISIBLE_COUNT,
            gap: 6.0,
            haptics: true,
            tilt: false,
            fade: true,
            fade_surface: None,
            indicator: WheelIndicatorStyle::default(),
            momentum_poll: false,
            reduced_motion: false,
            role: WheelRole::SpinButton,
            label: "Time".to_owned(),
            hour_label: "Hour".to_owned(),
            minute_label: "Minute".to_owned(),
            period_label: "Period".to_owned(),
            visual_state: State::Rest,
            lens: None,
            on_change: None,
        }
    }

    /// Sets the key prefix (`"{key}-hour"`, `"{key}-minute"`, `"{key}-period"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        if let Some(k) = nonblank(key) {
            self.key = k;
        }
        self
    }

    /// Sets 24-hour (`H24`, default) or 12-hour AM/PM (`H12`) mode.
    pub fn hour_cycle(mut self, cycle: HourCycle) -> Self {
        self.hour_cycle = cycle;
        self
    }

    /// Shorthand for selecting 12-hour (`true`) vs 24-hour (`false`) mode.
    pub fn hour_12(mut self, use_12_hour: bool) -> Self {
        self.hour_cycle = if use_12_hour { HourCycle::H12 } else { HourCycle::H24 };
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

    pub fn min(mut self, min: TimeValue) -> Self { self.min = Some(min); self }
    pub fn max(mut self, max: TimeValue) -> Self { self.max = Some(max); self }
    pub fn range(mut self, range: RangeInclusive<TimeValue>) -> Self {
        self.min = Some(*range.start());
        self.max = Some(*range.end());
        self
    }
    pub fn loop_hours(mut self, looping: bool) -> Self { self.loop_hours = looping; self }
    pub fn loop_minutes(mut self, looping: bool) -> Self { self.loop_minutes = looping; self }
    /// Shows or hides the centered `:` separator between hours and minutes (default `true`).
    pub fn show_separator(mut self, show: bool) -> Self { self.show_separator = show; self }
    pub fn item_height(mut self, height: f32) -> Self { self.item_height = sanitize_item_height(height); self }
    pub fn visible_count(mut self, count: usize) -> Self { self.visible_count = sanitize_visible_count(count); self }
    pub fn gap(mut self, gap: f32) -> Self { if gap.is_finite() { self.gap = gap.max(0.0); } self }
    pub fn haptics(mut self, enabled: bool) -> Self { self.haptics = enabled; self }
    pub fn tilt(mut self, enabled: bool) -> Self { self.tilt = enabled; self }
    pub fn fade(mut self, enabled: bool) -> Self { self.fade = enabled; self }
    pub fn fade_surface(mut self, surface: Color) -> Self { self.fade_surface = Some(surface); self.fade = true; self }
    pub fn indicator(mut self, style: WheelIndicatorStyle) -> Self { self.indicator = style; self }
    pub fn momentum_poll(mut self, enabled: bool) -> Self { self.momentum_poll = enabled; self }
    pub fn reduced_motion(mut self, reduced: bool) -> Self { self.reduced_motion = reduced; self }
    pub fn role(mut self, role: WheelRole) -> Self { self.role = role; self }

    /// Accessible name for the outer `role="group"` container (default `"Time"`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        if let Some(l) = nonblank(label) {
            self.label = l;
        }
        self
    }

    pub fn hour_label(mut self, label: impl Into<String>) -> Self {
        if let Some(l) = nonblank(label) {
            self.hour_label = l;
        }
        self
    }

    pub fn minute_label(mut self, label: impl Into<String>) -> Self {
        if let Some(l) = nonblank(label) {
            self.minute_label = l;
        }
        self
    }

    pub fn period_label(mut self, label: impl Into<String>) -> Self {
        if let Some(l) = nonblank(label) {
            self.period_label = l;
        }
        self
    }

    crate::controls::state_setters!(
        visual_state;
        /// Forces a visual state for galleries and stories.
        ;
        /// Disables all time wheel columns.
    );

    /// Binds this time wheel to its app-owned [`TimeWheelState`].
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'s> Fn(&'s mut S) -> &'s mut TimeWheelState + 'static,
    ) -> Self {
        self.lens = Some(Rc::new(move |s: StateAccess<'_>| s.cast::<S>().map(&f)));
        self
    }

    /// Called when the validated [`TimeValue`] changes.
    pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, TimeValue) + 'static) -> Self {
        self.on_change_tx(move |s: &mut S, t, _| f(s, t))
    }

    /// [`Self::on_change`] with access to [`Tx`].
    pub fn on_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, TimeValue, &mut Tx) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(move |s: StateAccess<'_>, t: TimeValue, tx: &mut Tx| {
            if let Some(app) = s.cast::<S>() {
                f(app, t, tx);
            }
        }));
        self
    }

    fn style_column<'b, T: Clone + PartialEq + 'static>(
        &self,
        mut w: WheelPicker<'b, T>,
    ) -> WheelPicker<'b, T> {
        w = w
            .item_height(self.item_height)
            .visible_count(self.visible_count)
            .haptics(self.haptics)
            .tilt(self.tilt)
            .fade(self.fade)
            .indicator(self.indicator)
            .momentum_poll(self.momentum_poll)
            .reduced_motion(self.reduced_motion)
            .role(self.role)
            .state(self.visual_state);
        if let Some(surf) = self.fade_surface {
            w = w.fade_surface(surf);
        }
        w
    }

    /// Builds the time wheel element.
    pub fn build(self, k: &Kit) -> El {
        let (min_t, max_t) = resolve_time_bounds(self.min, self.max);
        let cur = clamp_time(self.state.value(), min_t, max_t);
        let step = normalize_minute_step(self.minute_step);
        let cycle = self.hour_cycle;
        let rollover = self.minute_rollover;
        let (cur_h12, cur_pm) = cur.hour12();
        let (_, cur_m_snapped) = snap_minute_step(cur.minute(), step);

        let hour_key = format!("{}-hour", self.key);
        let min_key = format!("{}-minute", self.key);
        let period_key = format!("{}-period", self.key);

        let hours: Vec<WheelOption<u8>> = match cycle {
            HourCycle::H24 => (0u8..24)
                .map(|h| {
                    let first = TimeValue::new(h, 0, 0);
                    let last = TimeValue::new(h, 59, 59);
                    let disabled = match (first, last) {
                        (Some(f), Some(l)) => {
                            min_t.is_some_and(|lo| l < lo) || max_t.is_some_and(|hi| f > hi)
                        }
                        _ => true,
                    };
                    WheelOption::new(h, format!("{h:02}")).disabled(disabled)
                })
                .collect(),
            HourCycle::H12 => (1u8..=12)
                .map(|h12| {
                    let h24 = TimeValue::MIDNIGHT
                        .with_hour12(h12, cur_pm)
                        .map_or(0, TimeValue::hour);
                    let first = TimeValue::new(h24, 0, 0);
                    let last = TimeValue::new(h24, 59, 59);
                    let disabled = match (first, last) {
                        (Some(f), Some(l)) => {
                            min_t.is_some_and(|lo| l < lo) || max_t.is_some_and(|hi| f > hi)
                        }
                        _ => true,
                    };
                    WheelOption::new(h12, format!("{h12:02}")).disabled(disabled)
                })
                .collect(),
        };

        let minutes: Vec<WheelOption<u8>> = minute_options(step)
            .into_iter()
            .map(|opt| {
                let m = opt.value;
                let first = TimeValue::new(cur.hour(), m, 0);
                let last = TimeValue::new(cur.hour(), m, 59);
                let disabled = match (first, last) {
                    (Some(f), Some(l)) => {
                        min_t.is_some_and(|lo| l < lo) || max_t.is_some_and(|hi| f > hi)
                    }
                    _ => true,
                };
                opt.disabled(disabled)
            })
            .collect();

        // Hour column.
        let mk_for_h = min_key.clone();
        let mut h_wheel = self
            .style_column(WheelPicker::new(&self.state.hour, &hours))
            .key(hour_key.clone())
            .value(Some(match cycle {
                HourCycle::H24 => cur.hour(),
                HourCycle::H12 => cur_h12,
            }))
            .label(self.hour_label.clone())
            .looping(self.loop_hours)
            .tabular_nums(true)
            .on_horizontal_key(Rc::new(move |dir, tx| {
                if dir > 0 {
                    tx.focus(mk_for_h.clone(), true);
                    true
                } else {
                    false
                }
            }));
        if let Some(lens) = &self.lens {
            let l = Rc::clone(lens);
            h_wheel = h_wheel.on_edit_erased(Rc::new(move |s| l(s).map(|st| &mut st.hour)));
        }
        {
            let (lens_cb, on_ch) = (self.lens.clone(), self.on_change.clone());
            h_wheel = h_wheel.on_change_erased(Rc::new(move |mut s, h: u8, tx| {
                let next = if let Some(l) = &lens_cb
                    && let Some(st) = l(s.reborrow())
                {
                    let raw = match cycle {
                        HourCycle::H24 => st.set_hour_24(h),
                        HourCycle::H12 => st.set_hour_12(h),
                    };
                    let clamped = clamp_time(raw, min_t, max_t);
                    if clamped != raw {
                        st.set_value(clamped, cycle, step, false)
                    } else {
                        clamped
                    }
                } else {
                    let raw = match cycle {
                        HourCycle::H24 => cur.with_hour(h).unwrap_or(cur),
                        HourCycle::H12 => cur.with_hour12(h, cur_pm).unwrap_or(cur),
                    };
                    clamp_time(raw, min_t, max_t)
                };
                if let Some(cb) = &on_ch {
                    cb(s, next, tx);
                }
            }));
        }

        // Minute column.
        let hk_for_m = hour_key;
        let pk_for_m = (cycle == HourCycle::H12).then(|| period_key.clone());
        let mut m_wheel = self
            .style_column(WheelPicker::new(&self.state.minute, &minutes))
            .key(min_key.clone())
            .value(Some(cur_m_snapped))
            .label(self.minute_label.clone())
            .looping(self.loop_minutes)
            .tabular_nums(true)
            .on_horizontal_key(Rc::new(move |dir, tx| {
                if dir < 0 {
                    tx.focus(hk_for_m.clone(), true);
                    true
                } else if dir > 0
                    && let Some(pk) = &pk_for_m
                {
                    tx.focus(pk.clone(), true);
                    true
                } else {
                    false
                }
            }));
        if let Some(lens) = &self.lens {
            let l = Rc::clone(lens);
            m_wheel = m_wheel.on_edit_erased(Rc::new(move |s| l(s).map(|st| &mut st.minute)));
        }
        {
            let (lens_cb, on_ch) = (self.lens.clone(), self.on_change.clone());
            m_wheel = m_wheel.on_change_erased(Rc::new(move |mut s, m: u8, tx| {
                let next = if let Some(l) = &lens_cb
                    && let Some(st) = l(s.reborrow())
                {
                    let raw = st.set_minute_with_rollover(m, step, rollover, cycle);
                    let clamped = clamp_time(raw, min_t, max_t);
                    if clamped != raw {
                        st.set_value(clamped, cycle, step, false)
                    } else {
                        clamped
                    }
                } else {
                    clamp_time(cur.with_minute(m).unwrap_or(cur), min_t, max_t)
                };
                if let Some(cb) = &on_ch {
                    cb(s, next, tx);
                }
            }));
        }

        let mut container = row()
            .key(self.key.clone())
            .role("group")
            .label(self.label.clone())
            .gap(self.gap)
            .items_center()
            .child(h_wheel.build(k));

        if self.show_separator {
            let sep_color = if self.visual_state == State::Disabled {
                k.c.text_faint
            } else {
                k.c.text_muted
            };
            container = container.child(
                text(":")
                    .font(tabular(k.ty.body_medium))
                    .color(sep_color)
                    .unselectable()
                    .a11y_hidden(),
            );
        }

        container = container.child(m_wheel.build(k));

        if cycle == HourCycle::H12 {
            let am_disabled = min_t.is_some_and(|lo| TimeValue::NOON <= lo);
            let pm_disabled = max_t.is_some_and(|hi| hi < TimeValue::NOON);
            let periods = [
                WheelOption::new(false, self.am_label.clone()).disabled(am_disabled),
                WheelOption::new(true, self.pm_label.clone()).disabled(pm_disabled),
            ];
            let mk_for_p = min_key;
            let mut p_wheel = self
                .style_column(WheelPicker::new(&self.state.period, &periods))
                .key(period_key)
                .value(Some(cur_pm))
                .label(self.period_label.clone())
                .looping(false)
                .on_horizontal_key(Rc::new(move |dir, tx| {
                    if dir < 0 {
                        tx.focus(mk_for_p.clone(), true);
                        true
                    } else {
                        false
                    }
                }));
            if let Some(lens) = &self.lens {
                let l = Rc::clone(lens);
                p_wheel = p_wheel.on_edit_erased(Rc::new(move |s| l(s).map(|st| &mut st.period)));
            }
            let (lens_cb, on_ch) = (self.lens, self.on_change);
            p_wheel = p_wheel.on_change_erased(Rc::new(move |mut s, pm: bool, tx| {
                let next = if let Some(l) = &lens_cb
                    && let Some(st) = l(s.reborrow())
                {
                    let raw = st.set_pm(pm);
                    let clamped = clamp_time(raw, min_t, max_t);
                    if clamped != raw {
                        st.set_value(clamped, cycle, step, false)
                    } else {
                        clamped
                    }
                } else {
                    clamp_time(cur.with_pm(pm), min_t, max_t)
                };
                if let Some(cb) = &on_ch {
                    cb(s, next, tx);
                }
            }));
            container = container.child(p_wheel.build(k));
        }

        container
    }
}