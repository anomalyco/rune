//! Disabled-digit helpers for driving existing [`DateFieldState`], [`TimeFieldState`], and
//! [`DateTimeFieldState`] controls with a focus-routed [`super::NumberPad`].

use rune_headless::{
    DateFieldState, DateSegment, DateTimeFieldState, DateTimeSegment, DateTimeValue, DateValue,
    HourCycle, SegmentEditPhase, TimeFieldState, TimeSegment, TimeValue,
};

use super::date::{MAX_YEAR, MIN_YEAR};

/// Computes disabled keypad digits (`mask[d] == true`) for the currently focused segment of a
/// [`DateFieldState`], accounting for partial multi-digit typing in [`SegmentEditPhase`] and
/// optional inclusive `min`/`max` bounds.
pub fn date_disabled_digits(
    state: &DateFieldState,
    min: Option<DateValue>,
    max: Option<DateValue>,
) -> [bool; 10] {
    date_phase_disabled_digits(state.phase(), state.value(), min, max)
}

/// Computes disabled keypad digits (`mask[d] == true`) for the currently focused segment of a
/// [`TimeFieldState`]. All digits are disabled when the AM/PM period segment holds focus.
pub fn time_disabled_digits(
    state: &TimeFieldState,
    cycle: HourCycle,
    min: Option<TimeValue>,
    max: Option<TimeValue>,
) -> [bool; 10] {
    time_phase_disabled_digits(state.phase(), state.value(), cycle, min, max)
}

/// Computes disabled keypad digits (`mask[d] == true`) for the currently focused segment of a
/// [`DateTimeFieldState`].
pub fn date_time_disabled_digits(
    state: &DateTimeFieldState,
    cycle: HourCycle,
    min: Option<DateTimeValue>,
    max: Option<DateTimeValue>,
) -> [bool; 10] {
    match state.phase() {
        SegmentEditPhase::Idle => [false; 10],
        SegmentEditPhase::Focused { segment: DateTimeSegment::Date(seg) }
        | SegmentEditPhase::AutoAdvanced { segment: DateTimeSegment::Date(seg) } => {
            date_phase_disabled_digits(
                SegmentEditPhase::Focused { segment: seg },
                state.date(),
                min.map(DateTimeValue::date),
                max.map(DateTimeValue::date),
            )
        }
        SegmentEditPhase::Typing { segment: DateTimeSegment::Date(seg), buffer, digits } => {
            date_phase_disabled_digits(
                SegmentEditPhase::Typing { segment: seg, buffer, digits },
                state.date(),
                min.map(DateTimeValue::date),
                max.map(DateTimeValue::date),
            )
        }
        SegmentEditPhase::Focused { segment: DateTimeSegment::Time(seg) }
        | SegmentEditPhase::AutoAdvanced { segment: DateTimeSegment::Time(seg) } => {
            let (t_min, t_max) = effective_dt_time_bounds(state.date(), min, max);
            time_phase_disabled_digits(
                SegmentEditPhase::Focused { segment: seg },
                state.time(),
                cycle,
                t_min,
                t_max,
            )
        }
        SegmentEditPhase::Typing { segment: DateTimeSegment::Time(seg), buffer, digits } => {
            let (t_min, t_max) = effective_dt_time_bounds(state.date(), min, max);
            time_phase_disabled_digits(
                SegmentEditPhase::Typing { segment: seg, buffer, digits },
                state.time(),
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
    current: Option<DateValue>,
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
            let cur_y = current.map(DateValue::year);
            let lo = match (cur_y, min) {
                (Some(y), Some(b)) if y == b.year() => u32::from(b.month()),
                _ => 1,
            };
            let hi = match (cur_y, max) {
                (Some(y), Some(b)) if y == b.year() => u32::from(b.month()),
                _ => 12,
            };
            (2u8, lo, hi)
        }
        DateSegment::Day => {
            let max_in_month =
                current.map_or(31, |d| DateValue::days_in_month(d.year(), d.month())).max(28);
            let lo = match (current, min) {
                (Some(d), Some(b)) if d.year() == b.year() && d.month() == b.month() => {
                    u32::from(b.day())
                }
                _ => 1,
            };
            let hi = match (current, max) {
                (Some(d), Some(b)) if d.year() == b.year() && d.month() == b.month() => {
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
    current: Option<TimeValue>,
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
        (TimeSegment::Hour, HourCycle::H12) => (1, 12),
        (TimeSegment::Minute, _) => {
            let cur_h = current.map(TimeValue::hour);
            let lo = match (cur_h, min) {
                (Some(h), Some(b)) if h == b.hour() => u32::from(b.minute()),
                _ => 0,
            };
            let hi = match (cur_h, max) {
                (Some(h), Some(b)) if h == b.hour() => u32::from(b.minute()),
                _ => 59,
            };
            (lo, hi)
        }
        (TimeSegment::Second, _) => {
            let lo = match (current, min) {
                (Some(t), Some(b)) if t.hour() == b.hour() && t.minute() == b.minute() => {
                    u32::from(b.second())
                }
                _ => 0,
            };
            let hi = match (current, max) {
                (Some(t), Some(b)) if t.hour() == b.hour() && t.minute() == b.minute() => {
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

/// Evaluates [`rune_headless::step_segment_phase`]'s digit reachability for one segment.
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