//! Shared year/month/day slot storage, segment formatting, and pure math for date and date-time
//! fields.

use super::labels::DateLabels;
use super::machine::{DateSegment, FormattedSegment, step_segment};
use super::value::{DateFieldFormat, DateValue, MAX_YEAR, MIN_YEAR, clamp_year};

/// Default reference year used when stepping or formatting an empty year slot.
pub(crate) const DEFAULT_STEP_YEAR: i32 = 2026;

/// Partial year/month/day drafts used by [`DateFieldState`](super::DateFieldState) and
/// [`DateTimeFieldState`](super::DateTimeFieldState).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DateSlots {
    pub year: Option<i32>,
    pub month: Option<u8>,
    pub day: Option<u8>,
}

impl DateSlots {
    pub(crate) fn from_option(value: Option<DateValue>) -> Self {
        value.map_or_else(Self::default, Self::from_date)
    }

    pub(crate) fn from_date(d: DateValue) -> Self {
        Self {
            year: Some(d.year()),
            month: Some(d.month()),
            day: Some(d.day()),
        }
    }

    pub(crate) fn sync_from(&mut self, d: DateValue) {
        *self = Self::from_date(d);
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn assembled(&self) -> Option<DateValue> {
        DateValue::new(self.year?, self.month?, self.day?)
    }

    pub(crate) const fn has_any(&self) -> bool {
        self.year.is_some() || self.month.is_some() || self.day.is_some()
    }

    pub(crate) const fn draft(&self, seg: DateSegment) -> Option<u32> {
        match seg {
            DateSegment::Year => match self.year {
                Some(y) if y >= 0 => Some(y as u32),
                _ => None,
            },
            DateSegment::Month => match self.month {
                Some(m) => Some(m as u32),
                None => None,
            },
            DateSegment::Day => match self.day {
                Some(d) => Some(d as u32),
                None => None,
            },
        }
    }

    pub(crate) fn max_day(&self) -> u8 {
        let y = self.year.unwrap_or(DEFAULT_STEP_YEAR);
        let m = self.month.unwrap_or(1);
        DateValue::days_in_month(y, m).max(28)
    }

    pub(crate) fn clamp_day(&mut self) {
        if let (Some(y), Some(m), Some(d)) = (self.year, self.month, self.day) {
            let max_d = DateValue::days_in_month(y, m);
            if d > max_d {
                self.day = Some(max_d);
            }
        }
    }

    // A day already within `max_day()` (`>= 28`) never exceeds a known month, so the trailing
    // `clamp_day` only ever adjusts a day after a year or month change.
    pub(crate) fn apply_segment_number(&mut self, seg: DateSegment, val: u32) {
        match seg {
            DateSegment::Year => self.year = Some(clamp_year(val as i32)),
            DateSegment::Month => self.month = Some(val.clamp(1, 12) as u8),
            DateSegment::Day => self.day = Some(val.clamp(1, u32::from(self.max_day())) as u8),
        }
        self.clamp_day();
    }

    pub(crate) fn clear_segment(&mut self, seg: DateSegment, allow_empty: bool) {
        match seg {
            DateSegment::Year => self.year = (!allow_empty).then_some(DEFAULT_STEP_YEAR),
            DateSegment::Month => self.month = (!allow_empty).then_some(1),
            DateSegment::Day => self.day = (!allow_empty).then_some(1),
        }
        self.clamp_day();
    }

    pub(crate) fn step_segment(
        &mut self,
        seg: DateSegment,
        delta: i32,
        min: Option<DateValue>,
        max: Option<DateValue>,
        wrap: bool,
    ) {
        match seg {
            DateSegment::Year => {
                let base = self
                    .year
                    .unwrap_or_else(|| min.map_or(DEFAULT_STEP_YEAR, DateValue::year));
                self.year = Some(step_segment(base, delta, MIN_YEAR, MAX_YEAR, 1, false));
                self.clamp_day();
            }
            DateSegment::Month => {
                let empty = (
                    min.map_or(1, DateValue::month),
                    max.map_or(12, DateValue::month),
                );
                self.month = Some(step_part(self.month, delta, 3, 12, wrap, empty));
                self.clamp_day();
            }
            DateSegment::Day => {
                let max_d = self.max_day();
                let empty = (
                    min.map_or(1, DateValue::day),
                    max.map_or(max_d, DateValue::day),
                );
                self.day = Some(step_part(self.day, delta, 7, i32::from(max_d), wrap, empty));
            }
        }
    }

    pub(crate) fn limit_segment(
        &mut self,
        seg: DateSegment,
        to_max: bool,
        min: Option<DateValue>,
        max: Option<DateValue>,
    ) {
        match seg {
            DateSegment::Year if to_max => self.year = Some(max.map_or(MAX_YEAR, DateValue::year)),
            DateSegment::Year => self.year = Some(min.map_or(MIN_YEAR, DateValue::year)),
            DateSegment::Month => self.month = Some(if to_max { 12 } else { 1 }),
            DateSegment::Day => self.day = Some(if to_max { self.max_day() } else { 1 }),
        }
        self.clamp_day();
    }

    /// Formats one date segment into visible text and spinbutton accessibility metadata,
    /// respecting `format.pad_month()` / `format.pad_day()` while preserving a typed leading zero
    /// during active digit entry.
    pub(crate) fn format_segment(
        &self,
        seg: DateSegment,
        typing: Option<(u32, u8)>,
        format: &DateFieldFormat,
        labels: Option<&DateLabels>,
    ) -> FormattedSegment {
        let (value, pad_width, empty, (min, max, fallback)) = match seg {
            DateSegment::Year => (
                self.year.map(i64::from),
                4usize,
                "----",
                (
                    f64::from(MIN_YEAR),
                    f64::from(MAX_YEAR),
                    f64::from(DEFAULT_STEP_YEAR),
                ),
            ),
            DateSegment::Month => (
                self.month.map(i64::from),
                if format.pad_month() { 2 } else { 1 },
                "--",
                (1.0, 12.0, 1.0),
            ),
            DateSegment::Day => (
                self.day.map(i64::from),
                if format.pad_day() { 2 } else { 1 },
                "--",
                (1.0, f64::from(self.max_day()), 1.0),
            ),
        };
        let shown = match typing {
            Some((buf, digits)) => {
                let width = match seg {
                    DateSegment::Year => usize::from(digits).max(1),
                    DateSegment::Month | DateSegment::Day => pad_width.max(usize::from(digits)),
                };
                Some((i64::from(buf), width))
            }
            None => value.map(|v| (v, pad_width)),
        };
        match shown {
            Some((v, width)) => {
                let display = format!("{v:0width$}");
                FormattedSegment {
                    a11y_value: display.clone(),
                    display,
                    placeholder: false,
                    range: Some((v as f64, min, max, 1.0)),
                }
            }
            None => FormattedSegment {
                display: labels.map_or(empty, |l| l.date_placeholder(seg)).to_owned(),
                placeholder: true,
                range: Some((fallback, min, max, 1.0)),
                a11y_value: labels.map_or("empty", DateLabels::empty_value).to_owned(),
            },
        }
    }
}

/// Steps a month or day draft by `delta` (`±10` pages by `page`), or seeds an empty draft
/// with `empty.0` when stepping up and `empty.1` when stepping down.
fn step_part(cur: Option<u8>, delta: i32, page: i32, hi: i32, wrap: bool, empty: (u8, u8)) -> u8 {
    let eff = match delta {
        10 => page,
        -10 => -page,
        d => d,
    };
    match cur {
        Some(v) => step_segment(i32::from(v), eff, 1, hi, 1, wrap) as u8,
        None if eff >= 0 => empty.0,
        None => empty.1,
    }
}
