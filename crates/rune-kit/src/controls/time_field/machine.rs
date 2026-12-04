//! Explicit state machine and pure segment-editing math for [`TimeField`](super::TimeField)
//! and [`DateTimeField`](super::DateTimeField).

use rune::machine::Effects;

use super::value::{DateOrder, DateTimeValue, HourCycle, TimeValue};

/// Editable segments of a [`TimeField`](super::TimeField).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TimeSegment {
    Hour,
    Minute,
    Second,
    Period,
}

impl TimeSegment {
    pub(crate) const fn key_suffix(self) -> &'static str {
        match self {
            TimeSegment::Hour => "hour",
            TimeSegment::Minute => "minute",
            TimeSegment::Second => "second",
            TimeSegment::Period => "period",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            TimeSegment::Hour => "Hour",
            TimeSegment::Minute => "Minute",
            TimeSegment::Second => "Second",
            TimeSegment::Period => "AM/PM",
        }
    }
}

/// Editable date segments of a [`DateTimeField`](super::DateTimeField).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DateSegment {
    Year,
    Month,
    Day,
}

impl DateSegment {
    pub(crate) const fn key_suffix(self) -> &'static str {
        match self {
            DateSegment::Year => "year",
            DateSegment::Month => "month",
            DateSegment::Day => "day",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            DateSegment::Year => "Year",
            DateSegment::Month => "Month",
            DateSegment::Day => "Day",
        }
    }
}

/// Combined segment identifier for [`DateTimeField`](super::DateTimeField).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DateTimeSegment {
    Date(DateSegment),
    Time(TimeSegment),
}

impl DateTimeSegment {
    pub(crate) const fn key_suffix(self) -> &'static str {
        match self {
            DateTimeSegment::Date(d) => d.key_suffix(),
            DateTimeSegment::Time(t) => t.key_suffix(),
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            DateTimeSegment::Date(d) => d.label(),
            DateTimeSegment::Time(t) => t.label(),
        }
    }
}

/// Focus and multi-digit typing state for a segmented control.
///
/// Only `Typing` carries a digit buffer, so leaving or stepping a segment cannot leave stale
/// partial digits behind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum EditPhase<Seg: Copy + Eq> {
    /// No segment has keyboard focus.
    #[default]
    Idle,
    /// `segment` is focused and ready for a fresh digit sequence or step.
    Focused { segment: Seg },
    /// `segment` is mid-way through a multi-digit entry.
    Typing { segment: Seg, buffer: u32, digits: u8 },
}

impl<Seg: Copy + Eq> EditPhase<Seg> {
    pub(crate) const fn active_segment(self) -> Option<Seg> {
        match self {
            EditPhase::Idle => None,
            EditPhase::Focused { segment } | EditPhase::Typing { segment, .. } => Some(segment),
        }
    }

    pub(crate) const fn is_focused(self) -> bool {
        !matches!(self, EditPhase::Idle)
    }

    pub(crate) fn typing_for(self, target: Seg) -> Option<(u32, u8)> {
        match self {
            EditPhase::Typing { segment, buffer, digits } if segment == target => Some((buffer, digits)),
            _ => None,
        }
    }
}

/// Input events for [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditEvent<Seg: Copy + Eq> {
    /// Focus arrived on `segment`.
    SegmentFocused(Seg),
    /// Focus left `segment` (moving to another segment or outside the field).
    SegmentBlurred(Seg),
    /// Focus left the entire field (including window deactivation).
    FieldBlurred,
    /// A non-typing edit (step, clear, programmatic set) settled any in-progress digit buffer.
    Settled(Seg),
    /// An ASCII digit (`0..=9`) was typed into `segment` with `max_digits` and range `[min, max]`.
    Digit { segment: Seg, digit: u32, max_digits: u8, min: u32, max: u32, zero_to_max: bool },
}

/// Effects returned by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditEffect<Seg: Copy + Eq> {
    /// Apply `value` to `segment`, and optionally advance focus to the next segment.
    ApplyDigit { segment: Seg, value: u32, advance: bool },
    /// The field lost focus and should commit/normalize any out-of-range or partial draft.
    CommitField,
}

/// Whether an edit changed a field's accepted value and, if so, what it became.
///
/// Replaces the opaque `(Option<Option<T>>, Option<T>)` pairs that dated every segment
/// operation: `Unchanged` reports nothing, `Cleared` reports `None`, and `Set(v)` reports
/// `Some(v)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change<T> {
    Unchanged,
    Cleared,
    Set(T),
}

impl<T: PartialEq> Change<T> {
    /// Compares the previously accepted value with the new one.
    pub(crate) fn between(previous: Option<T>, next: Option<T>) -> Self {
        if previous == next {
            Change::Unchanged
        } else {
            match next {
                Some(value) => Change::Set(value),
                None => Change::Cleared,
            }
        }
    }
}

/// Transitions `phase` on `event` and returns effects without performing side effects.
pub(crate) fn step<Seg: Copy + Eq>(
    phase: &mut EditPhase<Seg>,
    event: EditEvent<Seg>,
) -> Effects<EditEffect<Seg>> {
    match event {
        EditEvent::SegmentFocused(seg) => {
            *phase = EditPhase::Focused { segment: seg };
            Effects::none()
        }
        EditEvent::SegmentBlurred(seg) => {
            if phase.active_segment() == Some(seg) {
                *phase = EditPhase::Idle;
            }
            Effects::none()
        }
        EditEvent::FieldBlurred => {
            *phase = EditPhase::Idle;
            Effects::one(EditEffect::CommitField)
        }
        EditEvent::Settled(seg) => {
            *phase = EditPhase::Focused { segment: seg };
            Effects::none()
        }
        EditEvent::Digit { segment, digit, max_digits, min, max, zero_to_max } => {
            let (prev_buf, prev_digits) = match *phase {
                EditPhase::Typing { segment: s, buffer, digits } if s == segment => (buffer, digits),
                _ => (0, 0),
            };
            let next_buf = prev_buf.saturating_mul(10).saturating_add(digit);
            let next_digits = prev_digits.saturating_add(1);
            // Finish immediately once `max_digits` have been entered, or when no further digit
            // could keep `next_buf * 10` within `max` (e.g. typing `3` in a 0..=23 hour slot).
            let can_continue = next_digits < max_digits && next_buf.saturating_mul(10) <= max;
            if can_continue {
                *phase = EditPhase::Typing { segment, buffer: next_buf, digits: next_digits };
                if next_buf >= min {
                    Effects::one(EditEffect::ApplyDigit {
                        segment,
                        value: next_buf.clamp(min, max),
                        advance: false,
                    })
                } else {
                    Effects::none()
                }
            } else {
                *phase = EditPhase::Focused { segment };
                let resolved = if next_buf == 0 && zero_to_max && min > 0 {
                    max
                } else {
                    next_buf.clamp(min, max)
                };
                Effects::one(EditEffect::ApplyDigit { segment, value: resolved, advance: true })
            }
        }
    }
}

/// Ordered visible segments for a [`TimeField`](super::TimeField).
pub(crate) fn time_segments(cycle: HourCycle, show_seconds: bool) -> Vec<TimeSegment> {
    let mut out = Vec::with_capacity(4);
    out.push(TimeSegment::Hour);
    out.push(TimeSegment::Minute);
    if show_seconds {
        out.push(TimeSegment::Second);
    }
    if cycle == HourCycle::H12 {
        out.push(TimeSegment::Period);
    }
    out
}

/// Ordered date segments for a [`DateOrder`].
pub(crate) const fn date_segments(order: DateOrder) -> [DateSegment; 3] {
    match order {
        DateOrder::Ymd => [DateSegment::Year, DateSegment::Month, DateSegment::Day],
        DateOrder::Mdy => [DateSegment::Month, DateSegment::Day, DateSegment::Year],
        DateOrder::Dmy => [DateSegment::Day, DateSegment::Month, DateSegment::Year],
    }
}

/// Ordered combined segments for a [`DateTimeField`](super::DateTimeField).
pub(crate) fn date_time_segments(
    order: DateOrder,
    cycle: HourCycle,
    show_seconds: bool,
) -> Vec<DateTimeSegment> {
    let mut out = Vec::with_capacity(7);
    for d in date_segments(order) {
        out.push(DateTimeSegment::Date(d));
    }
    for t in time_segments(cycle, show_seconds) {
        out.push(DateTimeSegment::Time(t));
    }
    out
}

/// Adjacent segment in `segments` when moving by `offset` (`-1` or `+1`), stopping at ends.
pub(crate) fn neighbor<Seg: Copy + Eq>(segments: &[Seg], current: Seg, offset: isize) -> Option<Seg> {
    let idx = segments.iter().position(|&s| s == current)? as isize;
    let next = idx + offset;
    if next < 0 || (next as usize) >= segments.len() {
        None
    } else {
        Some(segments[next as usize])
    }
}

/// Steps an integer segment `cur` within `min..=max` by `delta` multiples of `step`.
///
/// When `wrap` is true, stepping past `max` wraps to `min` (and vice versa). When `wrap` is
/// false, the result clamps to `min..=max`.
pub(crate) fn step_segment(cur: i32, delta: i32, min: i32, max: i32, step: i32, wrap: bool) -> i32 {
    if min >= max {
        return min;
    }
    let step = step.max(1);
    let span = max - min + 1;
    if step == 1 {
        let raw = cur + delta;
        if wrap {
            min + (raw - min).rem_euclid(span)
        } else {
            raw.clamp(min, max)
        }
    } else {
        // Align stepping to multiples of `step` anchored at `min`.
        let offset = cur - min;
        let next = if delta > 0 {
            let snapped_up = ((offset / step) + 1) * step;
            snapped_up + (delta - 1) * step
        } else if delta < 0 {
            let snapped_down = if offset % step == 0 { offset - step } else { (offset / step) * step };
            snapped_down + (delta + 1) * step
        } else {
            offset
        };
        if wrap {
            let max_aligned = ((span - 1) / step) * step;
            let grid_span = max_aligned + step;
            min + next.rem_euclid(grid_span).min(max - min)
        } else {
            (min + next).clamp(min, max)
        }
    }
}

/// Sanitized configuration shared by [`TimeField`](super::TimeField) handlers.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TimeSpec {
    pub cycle: HourCycle,
    pub show_seconds: bool,
    pub minute_step: u8,
    pub second_step: u8,
    pub min: Option<TimeValue>,
    pub max: Option<TimeValue>,
    pub allow_empty: bool,
}

impl TimeSpec {
    pub(crate) fn normalized(
        cycle: HourCycle,
        show_seconds: bool,
        minute_step: u8,
        second_step: u8,
        min: Option<TimeValue>,
        max: Option<TimeValue>,
        allow_empty: bool,
    ) -> TimeSpec {
        let (min, max) = match (min, max) {
            (Some(lo), Some(hi)) if lo > hi => (Some(lo), Some(lo)),
            other => other,
        };
        TimeSpec {
            cycle,
            show_seconds,
            minute_step: minute_step.clamp(1, 59),
            second_step: second_step.clamp(1, 59),
            min,
            max,
            allow_empty,
        }
    }

    pub(crate) fn is_bounded(&self) -> bool {
        self.min.is_some() || self.max.is_some()
    }

    pub(crate) fn in_bounds(&self, v: TimeValue) -> bool {
        self.min.is_none_or(|lo| v >= lo) && self.max.is_none_or(|hi| v <= hi)
    }

    pub(crate) fn clamp(&self, v: TimeValue) -> TimeValue {
        let mut out = v;
        if let Some(lo) = self.min && out < lo {
            out = lo;
        }
        if let Some(hi) = self.max && out > hi {
            out = hi;
        }
        out
    }
}

/// Sanitized configuration shared by [`DateTimeField`](super::DateTimeField) handlers.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DateTimeSpec {
    pub order: DateOrder,
    pub time: TimeSpec,
    pub min: Option<DateTimeValue>,
    pub max: Option<DateTimeValue>,
    pub allow_empty: bool,
}

impl DateTimeSpec {
    pub(crate) fn normalized(
        order: DateOrder,
        time: TimeSpec,
        min: Option<DateTimeValue>,
        max: Option<DateTimeValue>,
    ) -> DateTimeSpec {
        let (min, max) = match (min, max) {
            (Some(lo), Some(hi)) if lo > hi => (Some(lo), Some(lo)),
            other => other,
        };
        let allow_empty = time.allow_empty;
        DateTimeSpec { order, time, min, max, allow_empty }
    }

    pub(crate) fn is_bounded(&self) -> bool {
        self.min.is_some() || self.max.is_some()
    }

    pub(crate) fn in_bounds(&self, v: DateTimeValue) -> bool {
        self.min.is_none_or(|lo| v >= lo) && self.max.is_none_or(|hi| v <= hi)
    }

    pub(crate) fn clamp(&self, v: DateTimeValue) -> DateTimeValue {
        let mut out = v;
        if let Some(lo) = self.min && out < lo {
            out = lo;
        }
        if let Some(hi) = self.max && out > hi {
            out = hi;
        }
        out
    }
}
