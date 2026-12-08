//! Fixed-slot 8-digit keypad buffer for local civil dates (`DD/MM/YYYY`, `MM/DD/YYYY`,
//! `YYYY-MM-DD`).

use rune_headless::{DateOrder, DateSegment, DateValue};

use super::entry::{PadEntryOutcome, PadKey};

pub(super) const MIN_YEAR: i32 = 1;
pub(super) const MAX_YEAR: i32 = 9999;

/// Fixed-slot 8-digit buffer for keypad date entry (`DD/MM/YYYY`, `MM/DD/YYYY`, or `YYYY-MM-DD`).
///
/// Rejects digits that cannot lead to any valid proleptic Gregorian [`DateValue`] within
/// `[min, max]` (including leap-year Feb 29 rules in every [`DateOrder`] layout), steps Backspace
/// backwards across segment boundaries one digit at a time, and exposes [`Self::disabled_digit`]
/// / [`Self::disabled_digits`] for greying out impossible keys on a [`super::NumberPad`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatePadBuffer {
    order: DateOrder,
    pub(super) digits: Vec<u8>,
    min: Option<DateValue>,
    max: Option<DateValue>,
}

impl Default for DatePadBuffer {
    fn default() -> Self {
        Self::new(DateOrder::Ymd)
    }
}

impl DatePadBuffer {
    /// Creates an empty date keypad buffer in `order`.
    pub fn new(order: DateOrder) -> Self {
        Self { order, digits: Vec::with_capacity(8), min: None, max: None }
    }

    /// Creates a date keypad buffer pre-filled with `date` (`None` for empty).
    pub fn from_value(order: DateOrder, date: Option<DateValue>) -> Self {
        let mut buf = Self::new(order);
        buf.set_value(date);
        buf
    }

    /// Restricts accepted dates to `>= min`.
    pub fn min(mut self, min: Option<DateValue>) -> Self {
        self.min = min;
        self
    }

    /// Restricts accepted dates to `<= max`.
    pub fn max(mut self, max: Option<DateValue>) -> Self {
        self.max = max;
        self
    }

    /// Updates the inclusive `min`/`max` date bounds in place.
    pub fn set_bounds(&mut self, min: Option<DateValue>, max: Option<DateValue>) {
        self.min = min;
        self.max = max;
    }

    /// Returns the configured [`DateOrder`].
    #[inline]
    pub const fn order(&self) -> DateOrder {
        self.order
    }

    /// Returns the entered raw digits (`0..=9`), up to 8 entries.
    #[inline]
    pub fn digits(&self) -> &[u8] {
        &self.digits
    }

    /// Number of digits entered so far (`0..=8`).
    #[inline]
    pub fn len(&self) -> usize {
        self.digits.len()
    }

    /// Whether no digits have been entered.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.digits.is_empty()
    }

    /// Whether all 8 date digits have been entered.
    #[inline]
    pub fn is_complete(&self) -> bool {
        self.digits.len() == 8
    }

    /// Returns the segment receiving the next digit, or `None` once all 8 digits are filled.
    pub fn active_segment(&self) -> Option<DateSegment> {
        let idx = self.digits.len();
        if idx >= 8 {
            return None;
        }
        Some(match self.order {
            DateOrder::Ymd => match idx {
                0..=3 => DateSegment::Year,
                4..=5 => DateSegment::Month,
                _ => DateSegment::Day,
            },
            DateOrder::Mdy => match idx {
                0..=1 => DateSegment::Month,
                2..=3 => DateSegment::Day,
                _ => DateSegment::Year,
            },
            DateOrder::Dmy => match idx {
                0..=1 => DateSegment::Day,
                2..=3 => DateSegment::Month,
                _ => DateSegment::Year,
            },
        })
    }

    /// Replaces the buffered digits with `date`, or clears when `None`.
    pub fn set_value(&mut self, date: Option<DateValue>) {
        self.digits.clear();
        let Some(d) = date else { return };
        let y = d.year().clamp(MIN_YEAR, MAX_YEAR) as u32;
        let y_digits = [
            ((y / 1000) % 10) as u8,
            ((y / 100) % 10) as u8,
            ((y / 10) % 10) as u8,
            (y % 10) as u8,
        ];
        let m_digits = [d.month() / 10, d.month() % 10];
        let d_digits = [d.day() / 10, d.day() % 10];
        match self.order {
            DateOrder::Ymd => {
                self.digits.extend_from_slice(&y_digits);
                self.digits.extend_from_slice(&m_digits);
                self.digits.extend_from_slice(&d_digits);
            }
            DateOrder::Mdy => {
                self.digits.extend_from_slice(&m_digits);
                self.digits.extend_from_slice(&d_digits);
                self.digits.extend_from_slice(&y_digits);
            }
            DateOrder::Dmy => {
                self.digits.extend_from_slice(&d_digits);
                self.digits.extend_from_slice(&m_digits);
                self.digits.extend_from_slice(&y_digits);
            }
        }
    }

    /// Returns the validated [`DateValue`] once all 8 digits are filled and within `[min, max]`.
    pub fn value(&self) -> Option<DateValue> {
        if self.digits.len() != 8 {
            return None;
        }
        let (y, m, day) = extract_date_slots(self.order, &self.digits);
        let year = i32::from(y[0]?) * 1000
            + i32::from(y[1]?) * 100
            + i32::from(y[2]?) * 10
            + i32::from(y[3]?);
        let month = m[0]? * 10 + m[1]?;
        let day = day[0]? * 10 + day[1]?;
        let d = DateValue::new(year, month, day)?;
        if self.min.is_some_and(|lo| d < lo) || self.max.is_some_and(|hi| d > hi) {
            return None;
        }
        Some(d)
    }

    /// Returns `true` when `digit` (`0..=9`) cannot produce any valid date in `[min, max]`.
    pub fn disabled_digit(&self, digit: u8) -> bool {
        if digit > 9 || self.digits.len() >= 8 {
            return true;
        }
        let mut trial = [0u8; 8];
        let n = self.digits.len();
        trial[..n].copy_from_slice(&self.digits);
        trial[n] = digit;
        !date_prefix_feasible(self.order, &trial[..=n], self.min, self.max)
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
    pub fn push_digit(&mut self, digit: u8) -> PadEntryOutcome<DateValue> {
        if self.disabled_digit(digit) {
            return PadEntryOutcome::Rejected;
        }
        self.digits.push(digit);
        if self.digits.len() == 8
            && let Some(val) = self.value()
        {
            return PadEntryOutcome::Completed(val);
        }
        PadEntryOutcome::Changed(self.value())
    }

    /// Removes the last entered digit, stepping backwards across segments automatically.
    pub fn pop_digit(&mut self) -> PadEntryOutcome<DateValue> {
        if self.digits.pop().is_some() {
            PadEntryOutcome::Changed(None)
        } else {
            PadEntryOutcome::Noop
        }
    }

    /// Clears all entered digits.
    pub fn clear(&mut self) -> PadEntryOutcome<DateValue> {
        if self.digits.is_empty() {
            PadEntryOutcome::Noop
        } else {
            self.digits.clear();
            PadEntryOutcome::Cleared
        }
    }

    /// Applies one [`PadKey`] to this date buffer.
    pub fn apply(&mut self, key: PadKey) -> PadEntryOutcome<DateValue> {
        match key {
            PadKey::Digit(d) => self.push_digit(d),
            PadKey::Backspace => self.pop_digit(),
            PadKey::Clear => self.clear(),
            PadKey::Action => PadEntryOutcome::Submitted,
            PadKey::Decimal | PadKey::Sign => PadEntryOutcome::Rejected,
        }
    }

    /// Formats the buffer with `'_'` placeholders (for example `"15/04/1992"` or `"15/0_/____"`).
    pub fn formatted(&self) -> String {
        self.formatted_with('_')
    }

    /// Formats the buffer using `placeholder` for unfilled slots.
    pub fn formatted_with(&self, placeholder: char) -> String {
        let sep = self.order.separator();
        let ch = |i: usize| -> char {
            self.digits.get(i).map_or(placeholder, |&d| (b'0' + d) as char)
        };
        let mut out = String::with_capacity(10);
        let groups: &[usize] = match self.order {
            DateOrder::Ymd => &[4, 2, 2],
            DateOrder::Mdy | DateOrder::Dmy => &[2, 2, 4],
        };
        let mut pos = 0;
        for (gi, &len) in groups.iter().enumerate() {
            if gi > 0 {
                out.push_str(sep);
            }
            for _ in 0..len {
                out.push(ch(pos));
                pos += 1;
            }
        }
        out
    }
}

fn extract_date_slots(
    order: DateOrder,
    digits: &[u8],
) -> ([Option<u8>; 4], [Option<u8>; 2], [Option<u8>; 2]) {
    let get = |i: usize| digits.get(i).copied();
    match order {
        DateOrder::Ymd => ([get(0), get(1), get(2), get(3)], [get(4), get(5)], [get(6), get(7)]),
        DateOrder::Mdy => ([get(4), get(5), get(6), get(7)], [get(0), get(1)], [get(2), get(3)]),
        DateOrder::Dmy => ([get(4), get(5), get(6), get(7)], [get(2), get(3)], [get(0), get(1)]),
    }
}

#[inline]
fn leap_years_up_to(year: i32) -> i32 {
    if year <= 0 { 0 } else { year / 4 - year / 100 + year / 400 }
}

#[inline]
fn has_leap_year_in_range(lo: i32, hi: i32) -> bool {
    lo <= hi && leap_years_up_to(hi) > leap_years_up_to(lo - 1)
}

#[inline]
pub(super) fn matches_two_digit(val: u8, pat: [Option<u8>; 2]) -> bool {
    pat[0].is_none_or(|d| val / 10 == d) && pat[1].is_none_or(|d| val % 10 == d)
}

fn year_range_for_pattern(pat: [Option<u8>; 4], min_y: i32, max_y: i32) -> Option<(i32, i32)> {
    let mut prefix = 0i32;
    let mut known = 0u32;
    for slot in pat {
        if let Some(d) = slot {
            prefix = prefix * 10 + i32::from(d);
            known += 1;
        } else {
            break;
        }
    }
    let scale = 10i32.pow(4 - known);
    let lo = (prefix * scale).max(min_y);
    let hi = (prefix * scale + scale - 1).min(max_y);
    (lo <= hi).then_some((lo, hi))
}

fn day_exists_in_month(pat: [Option<u8>; 2], lo: u8, hi: u8) -> bool {
    lo <= hi && (lo..=hi).any(|d| matches_two_digit(d, pat))
}

fn date_prefix_feasible(
    order: DateOrder,
    digits: &[u8],
    min: Option<DateValue>,
    max: Option<DateValue>,
) -> bool {
    if min.zip(max).is_some_and(|(lo, hi)| lo > hi) {
        return false;
    }
    let (y_pat, m_pat, d_pat) = extract_date_slots(order, digits);
    let min_y = min.map_or(MIN_YEAR, DateValue::year).max(MIN_YEAR);
    let max_y = max.map_or(MAX_YEAR, DateValue::year).min(MAX_YEAR);
    let Some((y_lo, y_hi)) = year_range_for_pattern(y_pat, min_y, max_y) else {
        return false;
    };

    for month in 1..=12u8 {
        if !matches_two_digit(month, m_pat) {
            continue;
        }
        if y_lo == y_hi {
            let max_d = DateValue::days_in_month(y_lo, month);
            let lo_d = match min {
                Some(b) if y_lo == b.year() && month < b.month() => continue,
                Some(b) if y_lo == b.year() && month == b.month() => b.day(),
                _ => 1,
            };
            let hi_d = match max {
                Some(b) if y_hi == b.year() && month > b.month() => continue,
                Some(b) if y_hi == b.year() && month == b.month() => b.day().min(max_d),
                _ => max_d,
            };
            if day_exists_in_month(d_pat, lo_d, hi_d) {
                return true;
            }
            continue;
        }

        let lo_ok = match min {
            Some(b) if y_lo == b.year() && month < b.month() => false,
            Some(b) if y_lo == b.year() && month == b.month() => {
                day_exists_in_month(d_pat, b.day(), DateValue::days_in_month(y_lo, month))
            }
            _ => day_exists_in_month(d_pat, 1, DateValue::days_in_month(y_lo, month)),
        };
        if lo_ok {
            return true;
        }

        let hi_ok = match max {
            Some(b) if y_hi == b.year() && month > b.month() => false,
            Some(b) if y_hi == b.year() && month == b.month() => {
                day_exists_in_month(d_pat, 1, b.day().min(DateValue::days_in_month(y_hi, month)))
            }
            _ => day_exists_in_month(d_pat, 1, DateValue::days_in_month(y_hi, month)),
        };
        if hi_ok {
            return true;
        }

        if y_lo + 1 <= y_hi - 1 {
            let max_d = if month == 2 && has_leap_year_in_range(y_lo + 1, y_hi - 1) {
                29
            } else {
                DateValue::days_in_month(2025, month)
            };
            if day_exists_in_month(d_pat, 1, max_d) {
                return true;
            }
        }
    }
    false
}