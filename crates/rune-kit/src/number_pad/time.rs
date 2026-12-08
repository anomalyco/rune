//! Fixed-slot keypad buffers for local civil times (`HH:MM`, `HH:MM:SS`) and combined
//! date-times.

use rune_headless::{DateOrder, DateTimeSegment, DateTimeValue, HourCycle, TimeSegment, TimeValue};

use super::date::{DatePadBuffer, matches_two_digit};
use super::entry::{PadEntryOutcome, PadKey};

const SECONDS_PER_DAY: u32 = 86_400;

/// Fixed-slot 4-digit (`HH:MM`) or 6-digit (`HH:MM:SS`) buffer for keypad time entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimePadBuffer {
    cycle: HourCycle,
    show_seconds: bool,
    pm: bool,
    digits: Vec<u8>,
    min: Option<TimeValue>,
    max: Option<TimeValue>,
}

impl Default for TimePadBuffer {
    fn default() -> Self {
        Self::new(HourCycle::H24)
    }
}

impl TimePadBuffer {
    /// Creates an empty time keypad buffer (`HH:MM`, seconds hidden).
    pub fn new(cycle: HourCycle) -> Self {
        Self {
            cycle,
            show_seconds: false,
            pm: false,
            digits: Vec::with_capacity(6),
            min: None,
            max: None,
        }
    }

    /// Creates a time keypad buffer pre-filled with `time` (`None` for empty).
    pub fn from_value(cycle: HourCycle, show_seconds: bool, time: Option<TimeValue>) -> Self {
        let mut buf = Self::new(cycle).show_seconds(show_seconds);
        buf.set_value(time);
        buf
    }

    /// Enables or disables the two-digit seconds slot (`HH:MM:SS`).
    pub fn show_seconds(mut self, show: bool) -> Self {
        self.show_seconds = show;
        let cap = self.capacity();
        if self.digits.len() > cap {
            self.digits.truncate(cap);
        }
        self
    }

    /// Restricts accepted times to `>= min`.
    pub fn min(mut self, min: Option<TimeValue>) -> Self {
        self.min = min;
        self
    }

    /// Restricts accepted times to `<= max`.
    pub fn max(mut self, max: Option<TimeValue>) -> Self {
        self.max = max;
        self
    }

    /// Updates the inclusive `min`/`max` time bounds in place.
    pub fn set_bounds(&mut self, min: Option<TimeValue>, max: Option<TimeValue>) {
        self.min = min;
        self.max = max;
    }

    /// Sets the AM/PM indicator used in [`HourCycle::H12`] mode.
    pub fn pm(mut self, pm: bool) -> Self {
        self.pm = pm;
        self
    }

    /// Updates AM/PM in place (`false` = AM, `true` = PM).
    pub fn set_pm(&mut self, pm: bool) {
        self.pm = pm;
    }

    /// Toggles AM/PM and returns the new `is_pm` flag.
    pub fn toggle_pm(&mut self) -> bool {
        self.pm = !self.pm;
        self.pm
    }

    /// Current AM/PM flag (used when `cycle() == HourCycle::H12`).
    #[inline]
    pub const fn is_pm(&self) -> bool {
        self.pm
    }

    /// Configured clock cycle.
    #[inline]
    pub const fn cycle(&self) -> HourCycle {
        self.cycle
    }

    /// Whether seconds are included (`6` digits instead of `4`).
    #[inline]
    pub const fn shows_seconds(&self) -> bool {
        self.show_seconds
    }

    /// Total digit capacity (`4` for `HH:MM`, `6` for `HH:MM:SS`).
    #[inline]
    pub const fn capacity(&self) -> usize {
        if self.show_seconds { 6 } else { 4 }
    }

    /// Raw entered digits (`0..=9`).
    #[inline]
    pub fn digits(&self) -> &[u8] {
        &self.digits
    }

    /// Number of digits entered so far.
    #[inline]
    pub fn len(&self) -> usize {
        self.digits.len()
    }

    /// Whether no digits have been entered.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.digits.is_empty()
    }

    /// Whether all required time digits have been entered.
    #[inline]
    pub fn is_complete(&self) -> bool {
        self.digits.len() == self.capacity()
    }

    /// Returns the segment receiving the next digit, or `None` when full.
    pub fn active_segment(&self) -> Option<TimeSegment> {
        let idx = self.digits.len();
        if idx >= self.capacity() {
            return None;
        }
        Some(match idx {
            0..=1 => TimeSegment::Hour,
            2..=3 => TimeSegment::Minute,
            _ => TimeSegment::Second,
        })
    }

    /// Replaces the buffered digits with `time`, or clears when `None`.
    pub fn set_value(&mut self, time: Option<TimeValue>) {
        self.digits.clear();
        let Some(t) = time else { return };
        self.pm = t.is_pm();
        let h = match self.cycle {
            HourCycle::H24 => t.hour(),
            HourCycle::H12 => t.hour12().0,
        };
        self.digits.push(h / 10);
        self.digits.push(h % 10);
        self.digits.push(t.minute() / 10);
        self.digits.push(t.minute() % 10);
        if self.show_seconds {
            self.digits.push(t.second() / 10);
            self.digits.push(t.second() % 10);
        }
    }

    /// Returns the validated [`TimeValue`] once all required digits are filled and within
    /// `[min, max]`.
    pub fn value(&self) -> Option<TimeValue> {
        if !self.is_complete() {
            return None;
        }
        let h_raw = self.digits[0] * 10 + self.digits[1];
        let hour = match self.cycle {
            HourCycle::H24 => (h_raw <= 23).then_some(h_raw)?,
            HourCycle::H12 => h12_to_h24(h_raw, self.pm)?,
        };
        let minute = self.digits[2] * 10 + self.digits[3];
        let second = if self.show_seconds { self.digits[4] * 10 + self.digits[5] } else { 0 };
        let t = TimeValue::new(hour, minute, second)?;
        if self.min.is_some_and(|lo| t < lo) || self.max.is_some_and(|hi| t > hi) {
            return None;
        }
        Some(t)
    }

    /// Steps a complete time value by `delta_minutes`, wrapping across midnight when unbounded or
    /// clamping to `[min, max]` when bounded. Returns `None` if the buffer is incomplete.
    pub fn step_minutes(&mut self, delta_minutes: i32) -> Option<TimeValue> {
        let cur = self.value()?;
        let raw = i64::from(cur.to_seconds()) + i64::from(delta_minutes) * 60;
        let next = if self.min.is_none() && self.max.is_none() {
            TimeValue::from_seconds_wrapped(raw)
        } else {
            let lo = i64::from(self.min.map_or(0, TimeValue::to_seconds));
            let hi = i64::from(self.max.map_or(SECONDS_PER_DAY - 1, TimeValue::to_seconds));
            if lo > hi {
                return None;
            }
            TimeValue::from_seconds(raw.clamp(lo, hi) as u32)?
        };
        self.set_value(Some(next));
        Some(next)
    }

    /// Returns `true` when `digit` (`0..=9`) cannot lead to any valid time in `[min, max]`.
    pub fn disabled_digit(&self, digit: u8) -> bool {
        if digit > 9 || self.digits.len() >= self.capacity() {
            return true;
        }
        let mut trial = [0u8; 6];
        let n = self.digits.len();
        trial[..n].copy_from_slice(&self.digits);
        trial[n] = digit;
        !time_prefix_feasible(
            self.cycle,
            self.show_seconds,
            self.pm,
            &trial[..=n],
            self.min,
            self.max,
        )
    }

    /// Returns a 10-element mask (`mask[d] == true` means digit `d` should be disabled).
    pub fn disabled_digits(&self) -> [bool; 10] {
        let mut mask = [false; 10];
        for (d, slot) in mask.iter_mut().enumerate() {
            *slot = self.disabled_digit(d as u8);
        }
        mask
    }

    /// Pushes one digit if valid at the current position.
    pub fn push_digit(&mut self, digit: u8) -> PadEntryOutcome<TimeValue> {
        if self.disabled_digit(digit) {
            return PadEntryOutcome::Rejected;
        }
        self.digits.push(digit);
        if self.is_complete()
            && let Some(val) = self.value()
        {
            return PadEntryOutcome::Completed(val);
        }
        PadEntryOutcome::Changed(self.value())
    }

    /// Removes the last entered digit, stepping backwards across segments automatically.
    pub fn pop_digit(&mut self) -> PadEntryOutcome<TimeValue> {
        if self.digits.pop().is_some() {
            PadEntryOutcome::Changed(None)
        } else {
            PadEntryOutcome::Noop
        }
    }

    /// Clears all entered digits.
    pub fn clear(&mut self) -> PadEntryOutcome<TimeValue> {
        if self.digits.is_empty() {
            PadEntryOutcome::Noop
        } else {
            self.digits.clear();
            PadEntryOutcome::Cleared
        }
    }

    /// Applies one [`PadKey`] to this time buffer.
    pub fn apply(&mut self, key: PadKey) -> PadEntryOutcome<TimeValue> {
        match key {
            PadKey::Digit(d) => self.push_digit(d),
            PadKey::Backspace => self.pop_digit(),
            PadKey::Clear => self.clear(),
            PadKey::Action => PadEntryOutcome::Submitted,
            PadKey::Decimal | PadKey::Sign => PadEntryOutcome::Rejected,
        }
    }

    /// Formats the buffer with `'_'` placeholders (for example `"09:30"`, `"09:3_"`, `"09:30 AM"`).
    pub fn formatted(&self) -> String {
        self.formatted_with('_')
    }

    /// Formats the buffer using `placeholder` for unfilled slots.
    pub fn formatted_with(&self, placeholder: char) -> String {
        let ch = |i: usize| -> char {
            self.digits.get(i).map_or(placeholder, |&d| (b'0' + d) as char)
        };
        let mut out = String::with_capacity(11);
        out.push(ch(0));
        out.push(ch(1));
        out.push(':');
        out.push(ch(2));
        out.push(ch(3));
        if self.show_seconds {
            out.push(':');
            out.push(ch(4));
            out.push(ch(5));
        }
        if self.cycle == HourCycle::H12 {
            out.push_str(if self.pm { " PM" } else { " AM" });
        }
        out
    }
}

/// Combined fixed-slot keypad buffer flowing seamlessly from date digits into time digits.
///
/// Backspace steps back from the time slots into the date slots automatically, and optional
/// `min`/`max` [`DateTimeValue`] bounds narrow time digits whenever the entered date falls on a
/// boundary day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DateTimePadBuffer {
    date: DatePadBuffer,
    time: TimePadBuffer,
    min: Option<DateTimeValue>,
    max: Option<DateTimeValue>,
}

impl Default for DateTimePadBuffer {
    fn default() -> Self {
        Self::new(DateOrder::Ymd, HourCycle::H24)
    }
}

impl DateTimePadBuffer {
    /// Creates an empty combined date-time keypad buffer.
    pub fn new(order: DateOrder, cycle: HourCycle) -> Self {
        Self {
            date: DatePadBuffer::new(order),
            time: TimePadBuffer::new(cycle),
            min: None,
            max: None,
        }
    }

    /// Enables or disables seconds (`14` digits instead of `12`).
    pub fn show_seconds(mut self, show: bool) -> Self {
        self.time = self.time.show_seconds(show);
        self
    }

    /// Restricts accepted date-times to `>= min`.
    pub fn min(mut self, min: Option<DateTimeValue>) -> Self {
        self.min = min;
        self.sync_bounds();
        self
    }

    /// Restricts accepted date-times to `<= max`.
    pub fn max(mut self, max: Option<DateTimeValue>) -> Self {
        self.max = max;
        self.sync_bounds();
        self
    }

    /// Access to the inner [`DatePadBuffer`].
    #[inline]
    pub fn date(&self) -> &DatePadBuffer {
        &self.date
    }

    /// Access to the inner [`TimePadBuffer`].
    #[inline]
    pub fn time(&self) -> &TimePadBuffer {
        &self.time
    }

    /// Sets AM/PM on the embedded [`TimePadBuffer`] (for [`HourCycle::H12`]).
    pub fn set_pm(&mut self, pm: bool) {
        self.time.set_pm(pm);
    }

    /// Toggles AM/PM on the embedded [`TimePadBuffer`] and returns the new `is_pm` flag.
    pub fn toggle_pm(&mut self) -> bool {
        self.time.toggle_pm()
    }

    /// Replaces the buffered digits with `dt`, or clears when `None`.
    pub fn set_value(&mut self, dt: Option<DateTimeValue>) {
        self.date.set_value(dt.map(DateTimeValue::date));
        self.time.set_value(dt.map(DateTimeValue::time));
        self.sync_bounds();
    }

    /// Total digits entered across date and time.
    #[inline]
    pub fn len(&self) -> usize {
        self.date.len() + self.time.len()
    }

    /// Whether both date and time buffers are empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.date.is_empty() && self.time.is_empty()
    }

    /// Whether both date and time buffers are completely filled.
    #[inline]
    pub fn is_complete(&self) -> bool {
        self.date.is_complete() && self.time.is_complete()
    }

    /// Active segment receiving the next digit, or `None` once full.
    pub fn active_segment(&self) -> Option<DateTimeSegment> {
        self.date
            .active_segment()
            .map(DateTimeSegment::Date)
            .or_else(|| self.time.active_segment().map(DateTimeSegment::Time))
    }

    /// Returns the validated [`DateTimeValue`] once complete and within `[min, max]`.
    pub fn value(&self) -> Option<DateTimeValue> {
        let d = self.date.value()?;
        let t = self.time.value()?;
        let dt = DateTimeValue::new(d, t);
        if self.min.is_some_and(|lo| dt < lo) || self.max.is_some_and(|hi| dt > hi) {
            return None;
        }
        Some(dt)
    }

    /// Returns `true` when `digit` (`0..=9`) is disallowed at the current slot.
    pub fn disabled_digit(&self, digit: u8) -> bool {
        if !self.date.is_complete() {
            if self.min.zip(self.max).is_some_and(|(lo, hi)| lo > hi) {
                return true;
            }
            self.date.disabled_digit(digit)
        } else {
            self.time.disabled_digit(digit)
        }
    }

    /// Returns a 10-element mask (`mask[d] == true` means digit `d` should be disabled).
    pub fn disabled_digits(&self) -> [bool; 10] {
        let mut mask = [false; 10];
        for (d, slot) in mask.iter_mut().enumerate() {
            *slot = self.disabled_digit(d as u8);
        }
        mask
    }

    /// Applies one [`PadKey`], routing digits into date then time and stepping Backspace back from
    /// time into date.
    pub fn apply(&mut self, key: PadKey) -> PadEntryOutcome<DateTimeValue> {
        match key {
            PadKey::Digit(d) => {
                if !self.date.is_complete() {
                    if self.disabled_digit(d) {
                        return PadEntryOutcome::Rejected;
                    }
                    let outcome = self.date.push_digit(d);
                    self.sync_bounds();
                    match outcome {
                        PadEntryOutcome::Rejected => PadEntryOutcome::Rejected,
                        _ => PadEntryOutcome::Changed(self.value()),
                    }
                } else {
                    self.sync_bounds();
                    match self.time.push_digit(d) {
                        PadEntryOutcome::Rejected => PadEntryOutcome::Rejected,
                        PadEntryOutcome::Completed(_) => match self.value() {
                            Some(dt) => PadEntryOutcome::Completed(dt),
                            None => PadEntryOutcome::Changed(None),
                        },
                        _ => PadEntryOutcome::Changed(self.value()),
                    }
                }
            }
            PadKey::Backspace => {
                if self.time.digits.pop().is_some() {
                    PadEntryOutcome::Changed(None)
                } else if self.date.digits.pop().is_some() {
                    self.sync_bounds();
                    PadEntryOutcome::Changed(None)
                } else {
                    PadEntryOutcome::Noop
                }
            }
            PadKey::Clear => {
                if self.is_empty() {
                    PadEntryOutcome::Noop
                } else {
                    self.date.digits.clear();
                    self.time.digits.clear();
                    self.sync_bounds();
                    PadEntryOutcome::Cleared
                }
            }
            PadKey::Action => PadEntryOutcome::Submitted,
            PadKey::Decimal | PadKey::Sign => PadEntryOutcome::Rejected,
        }
    }

    /// Formats the combined buffer with `'_'` placeholders (`"15/04/1992 09:30"`).
    pub fn formatted(&self) -> String {
        self.formatted_with('_')
    }

    /// Formats the combined buffer using `placeholder` for unfilled slots.
    pub fn formatted_with(&self, placeholder: char) -> String {
        format!("{} {}", self.date.formatted_with(placeholder), self.time.formatted_with(placeholder))
    }

    fn sync_bounds(&mut self) {
        self.date.set_bounds(self.min.map(DateTimeValue::date), self.max.map(DateTimeValue::date));
        let cur = self.date.value();
        let t_min = cur.and_then(|d| self.min.filter(|b| b.date() == d).map(DateTimeValue::time));
        let t_max = cur.and_then(|d| self.max.filter(|b| b.date() == d).map(DateTimeValue::time));
        self.time.set_bounds(t_min, t_max);
    }
}

#[inline]
fn h12_to_h24(hour12: u8, pm: bool) -> Option<u8> {
    if !(1..=12).contains(&hour12) {
        return None;
    }
    Some(match (hour12, pm) {
        (12, false) => 0,
        (12, true) => 12,
        (h, false) => h,
        (h, true) => h + 12,
    })
}

fn two_digit_bounds(pat: [Option<u8>; 2], max_val: u8) -> Option<(u8, u8)> {
    match pat {
        [None, _] => Some((0, max_val)),
        [Some(tens), None] => {
            let lo = tens.saturating_mul(10);
            if lo > max_val { None } else { Some((lo, (lo + 9).min(max_val))) }
        }
        [Some(tens), Some(ones)] => {
            let v = tens.saturating_mul(10).saturating_add(ones);
            if v > max_val { None } else { Some((v, v)) }
        }
    }
}

fn time_prefix_feasible(
    cycle: HourCycle,
    show_seconds: bool,
    pm: bool,
    digits: &[u8],
    min: Option<TimeValue>,
    max: Option<TimeValue>,
) -> bool {
    let min_sec = min.map_or(0, TimeValue::to_seconds);
    let max_sec = max.map_or(SECONDS_PER_DAY - 1, TimeValue::to_seconds);
    if min_sec > max_sec {
        return false;
    }
    let get = |i: usize| digits.get(i).copied();
    let h_pat = [get(0), get(1)];
    let m_pat = [get(2), get(3)];
    let s_pat = [get(4), get(5)];
    let Some((m_lo, m_hi)) = two_digit_bounds(m_pat, 59) else { return false };
    let (s_lo, s_hi) = if show_seconds {
        let Some(bounds) = two_digit_bounds(s_pat, 59) else { return false };
        bounds
    } else {
        (0, 0)
    };

    let check_hour = |h24: u8| -> bool {
        let base = u32::from(h24) * 3600;
        if show_seconds {
            let lo = base + u32::from(m_lo) * 60 + u32::from(s_lo);
            let hi = base + u32::from(m_hi) * 60 + u32::from(s_hi);
            lo <= max_sec && hi >= min_sec
        } else {
            (m_lo..=m_hi).any(|m| {
                let sec = base + u32::from(m) * 60;
                sec >= min_sec && sec <= max_sec
            })
        }
    };

    match cycle {
        HourCycle::H24 => (0..=23u8).any(|h| matches_two_digit(h, h_pat) && check_hour(h)),
        HourCycle::H12 => (1..=12u8).any(|h12| {
            matches_two_digit(h12, h_pat) && h12_to_h24(h12, pm).is_some_and(check_hour)
        }),
    }
}