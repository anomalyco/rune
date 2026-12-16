//! Explicit segment-editing state machine, WAI-ARIA `spinbutton` decoration, and pure math for
//! [`TimeField`](super::TimeField), [`DateField`](super::DateField), and
//! [`DateTimeField`](super::DateTimeField).

use std::sync::atomic::{AtomicU64, Ordering};

use rune::machine::Effects;
use rune::{El, HasPopup};

use super::calendar::DateConstraints;
use super::value::{DateFieldFormat, DateOrder, DateTimeValue, HourCycle, TimeValue};

static NEXT_FIELD_ID: AtomicU64 = AtomicU64::new(1);

/// Allocates a unique per-instance ID so multiple fields in the same window keep distinct
/// segment keys for [`Tx::focus`](rune::Tx::focus) navigation.
pub(crate) fn next_field_id() -> u64 {
    NEXT_FIELD_ID.fetch_add(1, Ordering::Relaxed)
}

/// Builds the deterministic element key for a field `prefix` and segment `suffix`.
pub fn seg_key(prefix: &str, suffix: &str) -> String {
    [prefix, "-", suffix].concat()
}

/// Editable segments of a [`TimeField`](super::TimeField).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimeSegment {
    Hour,
    Minute,
    Second,
    Period,
}

/// `(key_suffix, label)` per [`TimeSegment`], indexed by declaration order.
const TIME_NAMES: [(&str, &str); 4] = [
    ("hour", "Hour"),
    ("minute", "Minute"),
    ("second", "Second"),
    ("period", "AM/PM"),
];

impl TimeSegment {
    /// Key suffix appended after the field prefix (`"hour"`, `"minute"`, `"second"`, `"period"`).
    pub const fn key_suffix(self) -> &'static str {
        TIME_NAMES[self as usize].0
    }

    /// Default accessible label for this segment (`"Hour"`, `"Minute"`, `"Second"`, `"AM/PM"`).
    pub const fn label(self) -> &'static str {
        TIME_NAMES[self as usize].1
    }
}

/// Separator slot placed between adjacent [`TimeSegment`]s.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimeSeparator {
    /// Colon separator (`":"`) between hour/minute and minute/second.
    Colon,
    /// Spacing gap before the AM/PM period segment in 12-hour mode.
    Space,
}

/// Editable date segments of a [`DateField`](super::DateField) and
/// [`DateTimeField`](super::DateTimeField).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DateSegment {
    Year,
    Month,
    Day,
}

/// `(key_suffix, label)` per [`DateSegment`], indexed by declaration order.
const DATE_NAMES: [(&str, &str); 3] = [("year", "Year"), ("month", "Month"), ("day", "Day")];

impl DateSegment {
    /// Key suffix appended after the field prefix (`"year"`, `"month"`, `"day"`).
    pub const fn key_suffix(self) -> &'static str {
        DATE_NAMES[self as usize].0
    }

    /// Default accessible label for this segment (`"Year"`, `"Month"`, `"Day"`).
    pub const fn label(self) -> &'static str {
        DATE_NAMES[self as usize].1
    }
}

/// Combined segment identifier for [`DateTimeField`](super::DateTimeField).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DateTimeSegment {
    Date(DateSegment),
    Time(TimeSegment),
}

impl DateTimeSegment {
    /// Key suffix appended after the field prefix.
    pub const fn key_suffix(self) -> &'static str {
        match self {
            DateTimeSegment::Date(d) => d.key_suffix(),
            DateTimeSegment::Time(t) => t.key_suffix(),
        }
    }

    /// Default accessible label for this segment.
    pub const fn label(self) -> &'static str {
        match self {
            DateTimeSegment::Date(d) => d.label(),
            DateTimeSegment::Time(t) => t.label(),
        }
    }
}

/// Focus and multi-digit typing state for a segmented date/time control.
///
/// Only [`Self::Typing`] carries a digit buffer, so leaving or stepping a segment cannot leave
/// stale partial digits behind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SegmentEditPhase<Seg: Copy + Eq> {
    /// No segment has keyboard focus.
    #[default]
    Idle,
    /// `segment` is focused and ready for a fresh digit sequence or step.
    Focused { segment: Seg },
    /// Focus just auto-advanced into `segment` from a completed previous segment, so one
    /// immediate separator keystroke is swallowed without skipping `segment`.
    AutoAdvanced { segment: Seg },
    /// `segment` is mid-way through a multi-digit entry.
    Typing { segment: Seg, buffer: u32, digits: u8 },
}

impl<Seg: Copy + Eq> SegmentEditPhase<Seg> {
    /// The currently active (focused or typing) segment, if any.
    pub const fn active_segment(self) -> Option<Seg> {
        match self {
            SegmentEditPhase::Idle => None,
            SegmentEditPhase::Focused { segment }
            | SegmentEditPhase::AutoAdvanced { segment }
            | SegmentEditPhase::Typing { segment, .. } => Some(segment),
        }
    }

    /// Whether any segment inside the field currently has focus.
    pub const fn is_focused(self) -> bool {
        !matches!(self, SegmentEditPhase::Idle)
    }

    /// Returns `(buffer, digits)` if `target` is currently in [`Self::Typing`].
    pub fn typing_for(self, target: Seg) -> Option<(u32, u8)> {
        match self {
            SegmentEditPhase::Typing { segment, buffer, digits } if segment == target => {
                Some((buffer, digits))
            }
            _ => None,
        }
    }
}

/// Input events for [`step_segment_phase`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentEditEvent<Seg: Copy + Eq> {
    /// Focus arrived on `segment`.
    SegmentFocused(Seg),
    /// Focus left `segment` (moving to another segment or outside the field).
    SegmentBlurred(Seg),
    /// Focus left the entire field (including window deactivation).
    FieldBlurred,
    /// A non-typing edit (step, clear, programmatic set) settled any in-progress digit buffer.
    Settled(Seg),
    /// Digit entry on the previous segment completed and auto-advanced focus into `segment`.
    AutoAdvanced(Seg),
    /// A segment separator keystroke was typed while `segment` has focus.
    Separator(Seg),
    /// An ASCII digit (`0..=9`) was typed into `segment` with `max_digits` and range `[min, max]`.
    Digit { segment: Seg, digit: u32, max_digits: u8, min: u32, max: u32, zero_to_max: bool },
}

/// Side effects returned by [`step_segment_phase`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentEditEffect<Seg: Copy + Eq> {
    /// Apply `value` to `segment`, and optionally advance focus to the next segment.
    ApplyDigit { segment: Seg, value: u32, advance: bool },
    /// Advance focus from the current segment to the next segment.
    AdvanceFocus,
    /// The field lost focus and should commit/normalize any out-of-range or partial draft.
    CommitField,
}

/// Whether an edit changed a field's accepted value and, if so, what it became.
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
            next.map_or(Change::Cleared, Change::Set)
        }
    }
}

/// Transitions `phase` on `event` and returns effects without performing side effects.
pub fn step_segment_phase<Seg: Copy + Eq>(
    phase: &mut SegmentEditPhase<Seg>,
    event: SegmentEditEvent<Seg>,
) -> Effects<SegmentEditEffect<Seg>> {
    match event {
        SegmentEditEvent::SegmentFocused(seg) => {
            if !matches!(*phase, SegmentEditPhase::AutoAdvanced { segment } if segment == seg) {
                *phase = SegmentEditPhase::Focused { segment: seg };
            }
            Effects::none()
        }
        SegmentEditEvent::Settled(seg) => {
            *phase = SegmentEditPhase::Focused { segment: seg };
            Effects::none()
        }
        SegmentEditEvent::AutoAdvanced(seg) => {
            *phase = SegmentEditPhase::AutoAdvanced { segment: seg };
            Effects::none()
        }
        SegmentEditEvent::Separator(seg) => match *phase {
            SegmentEditPhase::AutoAdvanced { segment } if segment == seg => {
                *phase = SegmentEditPhase::Focused { segment: seg };
                Effects::none()
            }
            SegmentEditPhase::Focused { .. }
            | SegmentEditPhase::Typing { .. }
            | SegmentEditPhase::AutoAdvanced { .. } => {
                *phase = SegmentEditPhase::Focused { segment: seg };
                Effects::one(SegmentEditEffect::AdvanceFocus)
            }
            SegmentEditPhase::Idle => Effects::none(),
        },
        SegmentEditEvent::SegmentBlurred(seg) => {
            if phase.active_segment() == Some(seg) {
                *phase = SegmentEditPhase::Idle;
            }
            Effects::none()
        }
        SegmentEditEvent::FieldBlurred => {
            *phase = SegmentEditPhase::Idle;
            Effects::one(SegmentEditEffect::CommitField)
        }
        SegmentEditEvent::Digit { segment, digit, max_digits, min, max, zero_to_max } => {
            let (prev_buf, prev_digits) = phase.typing_for(segment).unwrap_or((0, 0));
            let next_buf = prev_buf.saturating_mul(10).saturating_add(digit);
            let next_digits = prev_digits.saturating_add(1);
            // Finish immediately once `max_digits` have been entered, or when no further digit
            // could keep `next_buf * 10` within `max` (e.g. typing `3` in a 0..=23 hour slot).
            let advance = next_digits >= max_digits || next_buf.saturating_mul(10) > max;
            *phase = if advance {
                SegmentEditPhase::Focused { segment }
            } else {
                SegmentEditPhase::Typing {
                    segment,
                    buffer: next_buf,
                    digits: next_digits,
                }
            };
            if !advance && next_buf < min {
                return Effects::none();
            }
            let value = if advance && next_buf == 0 && zero_to_max && min > 0 {
                max
            } else {
                next_buf.clamp(min, max)
            };
            Effects::one(SegmentEditEffect::ApplyDigit {
                segment,
                value,
                advance,
            })
        }
    }
}

/// Applies an effect-free phase transition (`SegmentFocused`, `SegmentBlurred`, `Settled`, or `AutoAdvanced`).
pub(crate) fn apply_no_effect<Seg: Copy + Eq>(
    phase: &mut SegmentEditPhase<Seg>,
    event: SegmentEditEvent<Seg>,
) {
    let effects = step_segment_phase(phase, event);
    debug_assert!(effects.is_empty());
}

/// Ordered visible segments for a [`TimeField`](super::TimeField).
pub fn time_segments(cycle: HourCycle, show_seconds: bool) -> Vec<TimeSegment> {
    let mut out = Vec::with_capacity(4);
    out.extend([TimeSegment::Hour, TimeSegment::Minute]);
    out.extend(show_seconds.then_some(TimeSegment::Second));
    out.extend((cycle == HourCycle::H12).then_some(TimeSegment::Period));
    out
}

/// Ordered date segments for a [`DateOrder`].
pub const fn date_segments(order: DateOrder) -> [DateSegment; 3] {
    match order {
        DateOrder::Ymd => [DateSegment::Year, DateSegment::Month, DateSegment::Day],
        DateOrder::Mdy => [DateSegment::Month, DateSegment::Day, DateSegment::Year],
        DateOrder::Dmy => [DateSegment::Day, DateSegment::Month, DateSegment::Year],
    }
}

/// Ordered combined segments for a [`DateTimeField`](super::DateTimeField).
pub fn date_time_segments(
    order: DateOrder,
    cycle: HourCycle,
    show_seconds: bool,
) -> Vec<DateTimeSegment> {
    let mut out = Vec::with_capacity(7);
    out.extend(date_segments(order).map(DateTimeSegment::Date));
    for t in time_segments(cycle, show_seconds) {
        out.push(DateTimeSegment::Time(t));
    }
    out
}

/// Adjacent segment in `segments` when moving by `offset` (`-1` or `+1`), stopping at ends.
pub(crate) fn neighbor<Seg: Copy + Eq>(segments: &[Seg], current: Seg, offset: isize) -> Option<Seg> {
    let idx = segments.iter().position(|&s| s == current)?;
    segments.get(idx.checked_add_signed(offset)?).copied()
}

/// Steps an integer segment `cur` within `min..=max` by `delta` multiples of `step`.
///
/// When `wrap` is true, stepping past `max` wraps to `min` (and vice versa). When `wrap` is
/// false, the result clamps to `min..=max`.
pub(crate) fn step_segment(cur: i32, delta: i32, min: i32, max: i32, step: i32, wrap: bool) -> i32 {
    if min >= max {
        return min;
    }
    // Align stepping to multiples of `step` anchored at `min` (a `step` of 1 is `cur + delta`).
    let step = step.max(1);
    let offset = cur - min;
    let next = if delta > 0 {
        ((offset / step) + 1) * step + (delta - 1) * step
    } else if delta < 0 {
        let snapped_down = if offset % step == 0 {
            offset - step
        } else {
            (offset / step) * step
        };
        snapped_down + (delta + 1) * step
    } else {
        offset
    };
    if wrap {
        // Wrap within the `step`-aligned grid that covers `min..=max`.
        let grid_span = ((max - min) / step) * step + step;
        min + next.rem_euclid(grid_span).min(max - min)
    } else {
        (min + next).clamp(min, max)
    }
}

/// Formatted display text and assistive-technology range/value metadata for one segment.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FormattedSegment {
    pub display: String,
    pub placeholder: bool,
    pub range: Option<(f64, f64, f64, f64)>,
    pub a11y_value: String,
}

/// Snapshot passed to `render_segment` callbacks on headless [`TimeField`](super::TimeField),
/// [`DateField`](super::DateField), and [`DateTimeField`](super::DateTimeField).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SegmentState<'a, Seg: Copy + Eq> {
    /// Which segment is being rendered.
    pub segment: Seg,
    /// Deterministic element key (`"{prefix}-{suffix}"`).
    pub key: &'a str,
    /// Accessible label (`"Hour"`, `"Minute"`, `"Year"`, etc.).
    pub label: &'a str,
    /// Visible formatted string (such as `"09"`, `"----"`, `"AM"`, or `"--"`).
    pub display: &'a str,
    /// `true` when the segment currently holds no value and renders a placeholder.
    pub placeholder: bool,
    /// `true` when this segment is active/focused and the field is enabled.
    pub active: bool,
    /// `true` when the field is currently marked invalid and enabled.
    pub invalid: bool,
    /// `true` when the field is read-only.
    pub read_only: bool,
    /// `true` when the field is disabled.
    pub disabled: bool,
    /// Optional numeric spinbutton range `(value, min, max, step)`.
    pub range: Option<(f64, f64, f64, f64)>,
    /// Accessible value text (`aria-valuetext`, e.g. `"09"`, `"PM"`, `"empty"`).
    pub a11y_value: &'a str,
}

/// Snapshot passed to `render_picker_button` callbacks on headless [`DateField`](super::DateField)
/// and [`DateTimeField`](super::DateTimeField).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PickerButtonState<'a> {
    /// Deterministic button element key (`"{prefix}-picker"`).
    pub key: &'a str,
    /// Whether the calendar popover is currently open (`aria-expanded`).
    pub open: bool,
    /// Whether the trigger button is disabled (`field disabled || read_only`).
    pub disabled: bool,
    /// Optional `aria-controls` target key for the popup content.
    pub controls: Option<&'a str>,
}

/// Applies WAI-ARIA `spinbutton` semantics and focusability onto a rendered segment element.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decorate_segment(
    mut seg: El,
    key: String,
    label: &str,
    a11y_value: String,
    range: Option<(f64, f64, f64, f64)>,
    invalid: bool,
    read_only: bool,
    disabled: bool,
) -> El {
    seg = seg
        .key(key)
        .role("spinbutton")
        .a11y_value(a11y_value)
        .invalid(invalid)
        .read_only(read_only)
        .disabled(disabled);
    if seg.label_ref().is_none_or(|l| l.trim().is_empty()) {
        seg = seg.label(label);
    }
    if let Some((val, min, max, step)) = range {
        seg = seg.range_value(val, min, max).range_step(step);
    }
    if !disabled {
        seg = seg.focusable(true).hit();
    }
    seg
}

/// Applies WAI-ARIA dialog-trigger `button` semantics onto a calendar popover trigger element.
pub(crate) fn decorate_picker_button(
    mut btn: El,
    key: String,
    label: &str,
    open: bool,
    controls: Option<String>,
    disabled: bool,
) -> El {
    btn = btn
        .key(key)
        .role("button")
        .has_popup(HasPopup::Dialog)
        .expanded(open)
        .disabled(disabled);
    if btn.label_ref().is_none_or(|l| l.trim().is_empty()) {
        btn = btn.label(label);
    }
    if let Some(ctrl) = controls.filter(|s| !s.is_empty()) {
        btn = btn.controls(ctrl);
    }
    if !disabled {
        btn = btn.focusable(true).hit();
    }
    btn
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
        let v = self.min.map_or(v, |lo| v.max(lo));
        self.max.map_or(v, |hi| v.min(hi))
    }
}

/// Sanitized configuration shared by [`DateField`](super::DateField) handlers.
#[derive(Clone)]
pub(crate) struct DateSpec {
    pub format: DateFieldFormat,
    pub constraints: DateConstraints,
    pub allow_empty: bool,
}

/// Sanitized configuration shared by [`DateTimeField`](super::DateTimeField) handlers.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DateTimeSpec {
    pub format: DateFieldFormat,
    pub time: TimeSpec,
    pub min: Option<DateTimeValue>,
    pub max: Option<DateTimeValue>,
    pub allow_empty: bool,
}

impl DateTimeSpec {
    pub(crate) fn normalized(
        format: DateFieldFormat,
        time: TimeSpec,
        min: Option<DateTimeValue>,
        max: Option<DateTimeValue>,
    ) -> DateTimeSpec {
        let (min, max) = match (min, max) {
            (Some(lo), Some(hi)) if lo > hi => (Some(lo), Some(lo)),
            other => other,
        };
        let allow_empty = time.allow_empty;
        DateTimeSpec { format, time, min, max, allow_empty }
    }

    pub(crate) fn is_bounded(&self) -> bool {
        self.min.is_some() || self.max.is_some()
    }

    pub(crate) fn in_bounds(&self, v: DateTimeValue) -> bool {
        self.min.is_none_or(|lo| v >= lo) && self.max.is_none_or(|hi| v <= hi)
    }

    pub(crate) fn clamp(&self, v: DateTimeValue) -> DateTimeValue {
        let v = self.min.map_or(v, |lo| v.max(lo));
        self.max.map_or(v, |hi| v.min(hi))
    }
}
