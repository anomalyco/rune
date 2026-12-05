//! Shared year/month/day slot storage, segment formatting, and pure math for date and date-time
//! fields.

use super::machine::{DateSegment, FormattedSegment, step_segment};
use super::value::{DateValue, MAX_YEAR, MIN_YEAR, clamp_year};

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
        match value {
            Some(d) => Self::from_date(d),
            None => Self::default(),
        }
    }

    pub(crate) fn from_date(d: DateValue) -> Self {
        Self { year: Some(d.year()), month: Some(d.month()), day: Some(d.day()) }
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

    pub(crate) fn apply_segment_number(&mut self, seg: DateSegment, val: u32) {
        match seg {
            DateSegment::Year => {
                self.year = Some(clamp_year(val as i32));
                self.clamp_day();
            }
            DateSegment::Month => {
                self.month = Some(val.clamp(1, 12) as u8);
                self.clamp_day();
            }
            DateSegment::Day => {
                let max_d = u32::from(self.max_day());
                self.day = Some(val.clamp(1, max_d) as u8);
            }
        }
    }

    pub(crate) fn clear_segment(&mut self, seg: DateSegment, allow_empty: bool) {
        match seg {
            DateSegment::Year => {
                self.year = if allow_empty { None } else { Some(DEFAULT_STEP_YEAR) };
                self.clamp_day();
            }
            DateSegment::Month => {
                self.month = if allow_empty { None } else { Some(1) };
                self.clamp_day();
            }
            DateSegment::Day => {
                self.day = if allow_empty { None } else { Some(1) };
            }
        }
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
                let base =
                    self.year.unwrap_or_else(|| min.map_or(DEFAULT_STEP_YEAR, DateValue::year));
                self.year = Some(step_segment(base, delta, MIN_YEAR, MAX_YEAR, 1, false));
                self.clamp_day();
            }
            DateSegment::Month => {
                let eff = match delta {
                    10 => 3,
                    -10 => -3,
                    d => d,
                };
                let next = match self.month {
                    Some(m) => step_segment(i32::from(m), eff, 1, 12, 1, wrap) as u8,
                    None => {
                        if eff >= 0 {
                            min.map_or(1, DateValue::month)
                        } else {
                            max.map_or(12, DateValue::month)
                        }
                    }
                };
                self.month = Some(next);
                self.clamp_day();
            }
            DateSegment::Day => {
                let max_d = i32::from(self.max_day());
                let eff = match delta {
                    10 => 7,
                    -10 => -7,
                    d => d,
                };
                let next = match self.day {
                    Some(d) => step_segment(i32::from(d), eff, 1, max_d, 1, wrap) as u8,
                    None => {
                        if eff >= 0 {
                            min.map_or(1, DateValue::day)
                        } else {
                            max.map_or(max_d as u8, DateValue::day)
                        }
                    }
                };
                self.day = Some(next);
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
            DateSegment::Year => {
                let target = if to_max {
                    max.map_or(MAX_YEAR, DateValue::year)
                } else {
                    min.map_or(MIN_YEAR, DateValue::year)
                };
                self.year = Some(target);
                self.clamp_day();
            }
            DateSegment::Month => {
                self.month = Some(if to_max { 12 } else { 1 });
                self.clamp_day();
            }
            DateSegment::Day => {
                let max_d = self.max_day();
                self.day = Some(if to_max { max_d } else { 1 });
            }
        }
    }

    /// Formats one date segment into visible text and spinbutton accessibility metadata.
    pub(crate) fn format_segment(
        &self,
        seg: DateSegment,
        typing: Option<(u32, u8)>,
    ) -> FormattedSegment {
        match seg {
            DateSegment::Year => {
                let (min, max) = (f64::from(MIN_YEAR), f64::from(MAX_YEAR));
                if let Some((buf, _)) = typing {
                    let disp = format!("{buf:04}");
                    return FormattedSegment {
                        display: disp.clone(),
                        placeholder: false,
                        range: Some((f64::from(buf), min, max, 1.0)),
                        a11y_value: disp,
                    };
                }
                match self.year {
                    Some(y) => {
                        let disp = format!("{y:04}");
                        FormattedSegment {
                            display: disp.clone(),
                            placeholder: false,
                            range: Some((f64::from(y), min, max, 1.0)),
                            a11y_value: disp,
                        }
                    }
                    None => FormattedSegment {
                        display: "----".to_owned(),
                        placeholder: true,
                        range: Some((f64::from(DEFAULT_STEP_YEAR), min, max, 1.0)),
                        a11y_value: "empty".to_owned(),
                    },
                }
            }
            DateSegment::Month => {
                if let Some((buf, _)) = typing {
                    let disp = format!("{buf:02}");
                    return FormattedSegment {
                        display: disp.clone(),
                        placeholder: false,
                        range: Some((f64::from(buf), 1.0, 12.0, 1.0)),
                        a11y_value: disp,
                    };
                }
                match self.month {
                    Some(m) => {
                        let disp = format!("{m:02}");
                        FormattedSegment {
                            display: disp.clone(),
                            placeholder: false,
                            range: Some((f64::from(m), 1.0, 12.0, 1.0)),
                            a11y_value: disp,
                        }
                    }
                    None => FormattedSegment {
                        display: "--".to_owned(),
                        placeholder: true,
                        range: Some((1.0, 1.0, 12.0, 1.0)),
                        a11y_value: "empty".to_owned(),
                    },
                }
            }
            DateSegment::Day => {
                let max_d = f64::from(self.max_day());
                if let Some((buf, _)) = typing {
                    let disp = format!("{buf:02}");
                    return FormattedSegment {
                        display: disp.clone(),
                        placeholder: false,
                        range: Some((f64::from(buf), 1.0, max_d, 1.0)),
                        a11y_value: disp,
                    };
                }
                match self.day {
                    Some(d) => {
                        let disp = format!("{d:02}");
                        FormattedSegment {
                            display: disp.clone(),
                            placeholder: false,
                            range: Some((f64::from(d), 1.0, max_d, 1.0)),
                            a11y_value: disp,
                        }
                    }
                    None => FormattedSegment {
                        display: "--".to_owned(),
                        placeholder: true,
                        range: Some((1.0, 1.0, max_d, 1.0)),
                        a11y_value: "empty".to_owned(),
                    },
                }
            }
        }
    }
}
