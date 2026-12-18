//! Disabled-digit helpers for driving existing [`DateFieldState`], [`TimeFieldState`], and
//! [`DateTimeFieldState`] controls with a focus-routed numeric keypad.

use crate::date_time::{
    DEFAULT_STEP_YEAR, DateFieldState, DateSegment, DateTimeFieldState, DateTimeSegment,
    DateTimeValue, DateValue, HourCycle, MAX_YEAR, MIN_YEAR, SegmentEditPhase, TimeFieldState,
    TimeSegment, TimeValue,
};

#[derive(Clone, Copy)]
struct DateDraft {
    year: Option<i32>,
    month: Option<u8>,
}

#[derive(Clone, Copy)]
struct TimeDraft {
    hour: Option<u8>,
    minute: Option<u8>,
    is_pm: Option<bool>,
}

/// Computes disabled keypad digits (`mask[d] == true`) for the currently focused segment of a
/// [`DateFieldState`], accounting for partial multi-digit typing in [`SegmentEditPhase`] and
/// optional inclusive `min`/`max` bounds.
pub fn date_disabled_digits(
    state: &DateFieldState,
    min: Option<DateValue>,
    max: Option<DateValue>,
) -> [bool; 10] {
    let draft = DateDraft { year: state.year(), month: state.month() };
    date_phase_disabled_digits(state.phase(), draft, min, max)
}

/// Computes disabled keypad digits (`mask[d] == true`) for the currently focused segment of a
/// [`TimeFieldState`]. All digits are disabled when the AM/PM period segment holds focus.
pub fn time_disabled_digits(
    state: &TimeFieldState,
    cycle: HourCycle,
    min: Option<TimeValue>,
    max: Option<TimeValue>,
) -> [bool; 10] {
    let draft = TimeDraft { hour: state.hour(), minute: state.minute(), is_pm: state.is_pm() };
    time_phase_disabled_digits(state.phase(), draft, cycle, min, max)
}

/// Computes disabled keypad digits (`mask[d] == true`) for the currently focused segment of a
/// [`DateTimeFieldState`].
pub fn date_time_disabled_digits(
    state: &DateTimeFieldState,
    cycle: HourCycle,
    min: Option<DateTimeValue>,
    max: Option<DateTimeValue>,
) -> [bool; 10] {
    let phase = state.phase();
    if matches!(phase, SegmentEditPhase::Idle) {
        return [false; 10];
    }
    if min.zip(max).is_some_and(|(lo, hi)| lo > hi) {
        return [true; 10];
    }
    let date_draft = DateDraft { year: state.year(), month: state.month() };
    let ts = state.time_state();
    let time_draft = TimeDraft { hour: ts.hour(), minute: ts.minute(), is_pm: ts.is_pm() };
    match phase {
        SegmentEditPhase::Idle => [false; 10],
        SegmentEditPhase::Focused { segment: DateTimeSegment::Date(seg) }
        | SegmentEditPhase::AutoAdvanced { segment: DateTimeSegment::Date(seg) } => {
            date_phase_disabled_digits(
                SegmentEditPhase::Focused { segment: seg },
                date_draft,
                min.map(DateTimeValue::date),
                max.map(DateTimeValue::date),
            )
        }
        SegmentEditPhase::Typing { segment: DateTimeSegment::Date(seg), buffer, digits } => {
            date_phase_disabled_digits(
                SegmentEditPhase::Typing { segment: seg, buffer, digits },
                date_draft,
                min.map(DateTimeValue::date),
                max.map(DateTimeValue::date),
            )
        }
        SegmentEditPhase::Focused { segment: DateTimeSegment::Time(seg) }
        | SegmentEditPhase::AutoAdvanced { segment: DateTimeSegment::Time(seg) } => {
            let (t_min, t_max) = effective_dt_time_bounds(state.date(), min, max);
            time_phase_disabled_digits(
                SegmentEditPhase::Focused { segment: seg },
                time_draft,
                cycle,
                t_min,
                t_max,
            )
        }
        SegmentEditPhase::Typing { segment: DateTimeSegment::Time(seg), buffer, digits } => {
            let (t_min, t_max) = effective_dt_time_bounds(state.date(), min, max);
            time_phase_disabled_digits(
                SegmentEditPhase::Typing { segment: seg, buffer, digits },
                time_draft,
                cycle,
                t_min,
                t_max,
            )
        }
    }
}

fn effective_dt_time_bounds(
    date: Option<DateValue>,
    min: Option<DateTimeValue>,
    max: Option<DateTimeValue>,
) -> (Option<TimeValue>, Option<TimeValue>) {
    let t_min = date.and_then(|d| min.filter(|b| b.date() == d).map(DateTimeValue::time));
    let t_max = date.and_then(|d| max.filter(|b| b.date() == d).map(DateTimeValue::time));
    (t_min, t_max)
}

fn date_phase_disabled_digits(
    phase: SegmentEditPhase<DateSegment>,
    draft: DateDraft,
    min: Option<DateValue>,
    max: Option<DateValue>,
) -> [bool; 10] {
    let (seg, buf, typed) = match phase {
        SegmentEditPhase::Idle => return [false; 10],
        SegmentEditPhase::Focused { segment } | SegmentEditPhase::AutoAdvanced { segment } => {
            (segment, 0, 0)
        }
        SegmentEditPhase::Typing { segment, buffer, digits } => (segment, buffer, digits),
    };
    if min.zip(max).is_some_and(|(lo, hi)| lo > hi) {
        return [true; 10];
    }
    let (max_digits, lo, hi) = match seg {
        DateSegment::Year => (
            4u8,
            min.map_or(MIN_YEAR, DateValue::year).max(MIN_YEAR) as u32,
            max.map_or(MAX_YEAR, DateValue::year).min(MAX_YEAR) as u32,
        ),
        DateSegment::Month => {
            let lo = match (draft.year, min) {
                (Some(y), Some(b)) if y == b.year() => u32::from(b.month()),
                _ => 1,
            };
            let hi = match (draft.year, max) {
                (Some(y), Some(b)) if y == b.year() => u32::from(b.month()),
                _ => 12,
            };
            (2u8, lo, hi)
        }
        DateSegment::Day => {
            let max_in_month = draft
                .month
                .map_or(31, |m| {
                    DateValue::days_in_month(draft.year.unwrap_or(DEFAULT_STEP_YEAR), m)
                })
                .max(28);
            let lo = match (draft.year, draft.month, min) {
                (Some(y), Some(m), Some(b)) if y == b.year() && m == b.month() => {
                    u32::from(b.day())
                }
                _ => 1,
            };
            let hi = match (draft.year, draft.month, max) {
                (Some(y), Some(m), Some(b)) if y == b.year() && m == b.month() => {
                    u32::from(b.day().min(max_in_month))
                }
                _ => u32::from(max_in_month),
            };
            (2u8, lo, hi)
        }
    };
    segment_disabled_mask(buf, typed, max_digits, lo, hi)
}

fn time_phase_disabled_digits(
    phase: SegmentEditPhase<TimeSegment>,
    draft: TimeDraft,
    cycle: HourCycle,
    min: Option<TimeValue>,
    max: Option<TimeValue>,
) -> [bool; 10] {
    let (seg, buf, typed) = match phase {
        SegmentEditPhase::Idle => return [false; 10],
        SegmentEditPhase::Focused { segment } | SegmentEditPhase::AutoAdvanced { segment } => {
            (segment, 0, 0)
        }
        SegmentEditPhase::Typing { segment, buffer, digits } => (segment, buffer, digits),
    };
    if seg == TimeSegment::Period {
        return [true; 10];
    }
    if min.zip(max).is_some_and(|(lo, hi)| lo > hi) {
        return [true; 10];
    }
    let (lo, hi) = match (seg, cycle) {
        (TimeSegment::Hour, HourCycle::H24) => {
            (u32::from(min.map_or(0, TimeValue::hour)), u32::from(max.map_or(23, TimeValue::hour)))
        }
        (TimeSegment::Hour, HourCycle::H12) => {
            return h12_hour_disabled_mask(buf, typed, draft.is_pm, min, max);
        }
        (TimeSegment::Minute, _) => {
            let lo = match (draft.hour, min) {
                (Some(h), Some(b)) if h == b.hour() => u32::from(b.minute()),
                _ => 0,
            };
            let hi = match (draft.hour, max) {
                (Some(h), Some(b)) if h == b.hour() => u32::from(b.minute()),
                _ => 59,
            };
            (lo, hi)
        }
        (TimeSegment::Second, _) => {
            let lo = match (draft.hour, draft.minute, min) {
                (Some(h), Some(m), Some(b)) if h == b.hour() && m == b.minute() => {
                    u32::from(b.second())
                }
                _ => 0,
            };
            let hi = match (draft.hour, draft.minute, max) {
                (Some(h), Some(m), Some(b)) if h == b.hour() && m == b.minute() => {
                    u32::from(b.second())
                }
                _ => 59,
            };
            (lo, hi)
        }
        (TimeSegment::Period, _) => return [true; 10],
    };
    segment_disabled_mask(buf, typed, 2, lo, hi)
}

/// Evaluates digit reachability for a 12-hour display segment (`1..=12`), whose valid display
/// hours can be non-contiguous across noon/midnight or when AM/PM is not yet chosen.
fn h12_hour_disabled_mask(
    buf: u32,
    typed: u8,
    is_pm: Option<bool>,
    min: Option<TimeValue>,
    max: Option<TimeValue>,
) -> [bool; 10] {
    let mut mask = [true; 10];
    if typed >= 2 {
        return mask;
    }
    let min_h = min.map_or(0, TimeValue::hour);
    let max_h = max.map_or(23, TimeValue::hour);
    // `TimeFieldState::apply_segment_number` defaults an unset period to AM on the first digit,
    // so mid-entry falls back to checking both periods when the active period has no valid hour
    // in `[min_h, max_h]` (e.g. typing `1` then `2` for `12:00..=12:59`).
    let period_has_valid = |pm: bool| if pm { max_h >= 12 } else { min_h < 12 };
    let effective_pm = is_pm.filter(|&pm| typed == 0 || period_has_valid(pm));
    let allowed = |h: u32| -> bool {
        if !(1..=12).contains(&h) {
            return false;
        }
        let am = (h % 12) as u8;
        let in_range = |h24: u8| h24 >= min_h && h24 <= max_h;
        match effective_pm {
            Some(false) => in_range(am),
            Some(true) => in_range(am + 12),
            None => in_range(am) || in_range(am + 12),
        }
    };
    for (d, slot) in mask.iter_mut().enumerate() {
        let d = d as u32;
        let reachable = if typed == 1 {
            allowed(buf.saturating_mul(10).saturating_add(d))
        } else {
            match d {
                0 => (1..=9).any(allowed),
                1 => allowed(1) || (10..=12).any(allowed),
                _ => allowed(d),
            }
        };
        *slot = !reachable;
    }
    mask
}

/// Evaluates [`crate::date_time::step_segment_phase`]'s digit reachability for one segment.
fn segment_disabled_mask(buf: u32, typed: u8, max_digits: u8, lo: u32, hi: u32) -> [bool; 10] {
    let mut mask = [true; 10];
    if lo > hi || typed >= max_digits {
        return mask;
    }
    let next_digits = typed + 1;
    let remaining = u32::from(max_digits - next_digits);
    let scale = 10u32.saturating_pow(remaining);
    for (d, slot) in mask.iter_mut().enumerate() {
        let next_buf = buf.saturating_mul(10).saturating_add(d as u32);
        let reachable = if remaining == 0 {
            next_buf >= lo && next_buf <= hi
        } else if next_buf.saturating_mul(10) <= hi {
            let range_lo = next_buf.saturating_mul(scale);
            let range_hi = range_lo.saturating_add(scale - 1);
            range_lo <= hi && range_hi >= lo
        } else {
            next_buf >= lo && next_buf <= hi
        };
        *slot = !reachable;
    }
    mask
}