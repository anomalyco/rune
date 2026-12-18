//! State container and segment-editing operations for [`TimeField`](super::TimeField).

use super::labels::DateLabels;
use super::machine::{
    Change, FormattedSegment, SegmentEditEvent, SegmentEditPhase, TimeSegment, TimeSpec,
    apply_no_effect, next_field_id, step_segment,
};
use super::value::{HourCycle, TimeValue};
use super::wiring::PasteSlot;

/// State for an editable [`TimeField`](super::TimeField): holds the validated [`TimeValue`]
/// (`None` when empty or incomplete), partial segment drafts, and the active segment / digit-entry
/// state machine.
///
/// Stores hours in canonical 24-hour form so toggling between [`HourCycle::H24`] and
/// [`HourCycle::H12`] preserves the exact time.
#[derive(Clone, Debug)]
pub struct TimeFieldState {
    pub(crate) id: u64,
    value: Option<TimeValue>,
    pub(crate) hour: Option<u8>,
    pub(crate) minute: Option<u8>,
    pub(crate) second: Option<u8>,
    pub(crate) pm: Option<bool>,
    pm_explicit: bool,
    pub(crate) phase: SegmentEditPhase<TimeSegment>,
    pub(crate) paste: PasteSlot,
    out_of_range: bool,
}

impl Default for TimeFieldState {
    fn default() -> Self {
        TimeFieldState::empty()
    }
}

impl TimeFieldState {
    /// Creates state initialized to `value` (`None` for an empty field).
    pub fn new(value: Option<TimeValue>) -> TimeFieldState {
        let mut s = TimeFieldState {
            id: next_field_id(),
            value: None,
            hour: None,
            minute: None,
            second: None,
            pm: None,
            pm_explicit: false,
            phase: SegmentEditPhase::Idle,
            paste: PasteSlot::default(),
            out_of_range: false,
        };
        s.set_value(value);
        s
    }

    /// Creates an empty state (`value() == None`).
    pub fn empty() -> TimeFieldState {
        TimeFieldState::new(None)
    }

    /// Unique per-instance identifier used to build default segment keys (`"time-{id}-..."`) when
    /// no explicit key is configured on [`TimeField`](super::TimeField).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The last accepted valid [`TimeValue`] (`None` when empty or incomplete).
    pub fn value(&self) -> Option<TimeValue> {
        self.value
    }

    /// Current draft value stored in `segment`, or `None` if that segment is still empty
    /// (`TimeSegment::Period` returns `Some(0)` for AM and `Some(1)` for PM; hours use canonical
    /// 24-hour form `0..=23`).
    pub fn draft(&self, segment: TimeSegment) -> Option<u32> {
        match segment {
            TimeSegment::Hour => self.hour.map(u32::from),
            TimeSegment::Minute => self.minute.map(u32::from),
            TimeSegment::Second => self.second.map(u32::from),
            TimeSegment::Period => self.pm.map(u32::from),
        }
    }

    /// Current draft hour slot in canonical 24-hour form (`0..=23`), if entered.
    pub fn hour(&self) -> Option<u8> {
        self.hour
    }

    /// Current draft minute slot (`0..=59`), if entered.
    pub fn minute(&self) -> Option<u8> {
        self.minute
    }

    /// Current draft second slot (`0..=59`), if entered.
    pub fn second(&self) -> Option<u8> {
        self.second
    }

    /// Current draft AM/PM period (`Some(false)` for AM, `Some(true)` for PM), if entered.
    pub fn is_pm(&self) -> Option<bool> {
        self.pm
    }

    /// Returns `self.pm` only when explicitly selected (or loaded from a full `TimeValue` / H24
    /// entry), excluding the implicit AM default applied on the first H12 hour digit.
    #[inline]
    pub(crate) const fn explicit_pm(&self) -> Option<bool> {
        if self.pm_explicit { self.pm } else { None }
    }

    /// Whether any segment currently holds a draft value or an active in-progress digit buffer.
    pub fn has_draft(&self) -> bool {
        self.hour.is_some()
            || self.minute.is_some()
            || self.second.is_some()
            || self.pm.is_some()
            || matches!(self.phase, SegmentEditPhase::Typing { .. })
    }

    /// Whether the accepted value is empty (`None`).
    pub fn is_empty(&self) -> bool {
        self.value.is_none()
    }

    /// Whether any segment inside this field currently has keyboard focus.
    pub fn is_focused(&self) -> bool {
        self.phase.is_focused()
    }

    /// Current segment focus / multi-digit typing phase.
    pub fn phase(&self) -> SegmentEditPhase<TimeSegment> {
        self.phase
    }

    /// Whether the current edited time lies outside configured `min`/`max` bounds before commit.
    pub fn is_invalid(&self) -> bool {
        self.out_of_range
    }

    /// Programmatically sets the value, syncing all segments and clearing any out-of-range flag.
    pub fn set_value(&mut self, value: Option<TimeValue>) {
        self.value = value;
        self.load_slots(value);
        self.out_of_range = false;
        if let Some(seg) = self.phase.active_segment() {
            apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
        }
    }

    pub(crate) fn hour_raw(&self) -> Option<u8> {
        self.hour
    }

    pub(crate) fn minute_raw(&self) -> Option<u8> {
        self.minute
    }

    pub(crate) fn second_raw(&self) -> Option<u8> {
        self.second
    }

    pub(crate) fn pm_raw(&self) -> Option<bool> {
        self.pm
    }

    pub(crate) fn clear_slots(&mut self) {
        self.value = None;
        self.load_slots(None);
        self.out_of_range = false;
    }

    /// Overwrites every segment slot from `t` (`None` empties all of them).
    fn load_slots(&mut self, t: Option<TimeValue>) {
        self.hour = t.map(TimeValue::hour);
        self.minute = t.map(TimeValue::minute);
        self.second = t.map(TimeValue::second);
        self.pm = t.map(TimeValue::is_pm);
        self.pm_explicit = t.is_some();
    }

    /// Assembles a complete [`TimeValue`] from the current segment slots if all required parts
    /// for `spec` are present.
    pub(crate) fn assembled(&self, spec: &TimeSpec) -> Option<TimeValue> {
        let h = self.hour?;
        let m = self.minute?;
        let s = if spec.show_seconds {
            self.second?
        } else {
            self.second.unwrap_or(0)
        };
        if spec.cycle == HourCycle::H12 && self.pm.is_none() {
            return None;
        }
        TimeValue::new(h, m, s)
    }

    /// Recomputes `self.value` and `self.out_of_range` after a segment edit.
    pub(super) fn sync_after_edit(&mut self, spec: &TimeSpec) -> Change<TimeValue> {
        let previous = self.value;
        match self.assembled(spec) {
            Some(t) => {
                if spec.in_bounds(t) {
                    self.out_of_range = false;
                    self.value = Some(t);
                    Change::between(previous, Some(t))
                } else {
                    self.out_of_range = true;
                    Change::Unchanged
                }
            }
            None => {
                self.out_of_range = !spec.allow_empty && self.value.is_some();
                if spec.allow_empty && self.value.is_some() {
                    self.value = None;
                    Change::Cleared
                } else {
                    Change::Unchanged
                }
            }
        }
    }

    /// Commits any pending draft on Enter or blur, clamping out-of-range times to `[min, max]`
    /// and restoring the last accepted value when `!allow_empty`.
    pub(super) fn commit(&mut self, spec: &TimeSpec) -> (Change<TimeValue>, Option<TimeValue>) {
        if let Some(seg) = self.phase.active_segment() {
            apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
        }
        let next = match self.assembled(spec) {
            Some(t) => Some(spec.clamp(t)),
            None if spec.allow_empty => None,
            None => self.value.map(|v| spec.clamp(v)),
        };
        let changed = Change::between(self.value, next);
        if next.is_some() {
            self.load_slots(next);
        } else if !spec.allow_empty {
            self.clear_slots();
        }
        self.value = next;
        self.out_of_range = false;
        (changed, next)
    }

    /// Applies a single segment numeric value produced by digit typing or Assistive `SetValue`.
    pub(crate) fn apply_segment_number(&mut self, seg: TimeSegment, val: u32, cycle: HourCycle) {
        match seg {
            TimeSegment::Hour => match cycle {
                HourCycle::H24 => {
                    let h = val.min(23) as u8;
                    self.hour = Some(h);
                    self.pm = Some(h >= 12);
                    self.pm_explicit = true;
                }
                HourCycle::H12 => {
                    let h12 = val.clamp(1, 12) as u8;
                    let pm = self.pm.unwrap_or(false);
                    let h24 = match (h12, pm) {
                        (12, false) => 0,
                        (12, true) => 12,
                        (h, false) => h,
                        (h, true) => h + 12,
                    };
                    self.hour = Some(h24);
                    self.pm = Some(pm);
                }
            },
            TimeSegment::Minute => self.minute = Some(val.min(59) as u8),
            TimeSegment::Second => self.second = Some(val.min(59) as u8),
            TimeSegment::Period => self.set_period(val != 0),
        }
    }

    /// Sets AM (`false`) or PM (`true`), shifting `hour` by ±12 if present.
    pub(crate) fn set_period(&mut self, pm: bool) {
        if let Some(h) = self.hour {
            let shifted = match (h >= 12, pm) {
                (false, true) => h + 12,
                (true, false) => h - 12,
                _ => h,
            };
            self.hour = Some(shifted);
        }
        self.pm = Some(pm);
        self.pm_explicit = true;
    }

    /// Clears a single segment (`Backspace`/`Delete`).
    pub(crate) fn clear_segment(&mut self, seg: TimeSegment, allow_empty: bool, cycle: HourCycle) {
        match seg {
            TimeSegment::Hour => {
                if allow_empty {
                    self.hour = None;
                } else {
                    self.apply_segment_number(
                        TimeSegment::Hour,
                        if cycle == HourCycle::H12 { 12 } else { 0 },
                        cycle,
                    );
                }
            }
            TimeSegment::Minute => self.minute = (!allow_empty).then_some(0),
            TimeSegment::Second => self.second = (!allow_empty).then_some(0),
            TimeSegment::Period if allow_empty => {
                self.pm = None;
                self.pm_explicit = false;
            }
            TimeSegment::Period => self.set_period(false),
        }
    }

    /// Steps `seg` by `delta` (`±1` for Up/Down, `±10` for PageUp/PageDown).
    pub(crate) fn step_time_segment(
        &mut self,
        seg: TimeSegment,
        delta: i32,
        spec: &TimeSpec,
        clamp_bounds: bool,
    ) {
        let wrap = !clamp_bounds;
        match seg {
            TimeSegment::Hour => {
                let eff_delta = match delta {
                    10 => 3,
                    -10 => -3,
                    d => d,
                };
                match (spec.cycle, clamp_bounds) {
                    (HourCycle::H24, _) | (HourCycle::H12, true) => {
                        let next = match self.hour {
                            Some(h) => step_segment(h as i32, eff_delta, 0, 23, 1, wrap) as u8,
                            None => default_empty_hour(eff_delta, spec),
                        };
                        self.hour = Some(next);
                        self.pm = Some(next >= 12);
                        self.pm_explicit |= spec.cycle == HourCycle::H24;
                    }
                    (HourCycle::H12, false) => {
                        let pm = self.pm.unwrap_or(false);
                        let next12 = match self.hour {
                            Some(h) => {
                                let (h12, _) = TimeValue::new(h, 0, 0)
                                    .unwrap_or(TimeValue::MIDNIGHT)
                                    .hour12();
                                step_segment(h12 as i32, eff_delta, 1, 12, 1, true) as u8
                            }
                            None if eff_delta >= 0 => 12,
                            None => 11,
                        };
                        self.pm = Some(pm);
                        self.apply_segment_number(
                            TimeSegment::Hour,
                            u32::from(next12),
                            HourCycle::H12,
                        );
                    }
                }
            }
            TimeSegment::Minute => {
                let next = step_unit(
                    self.minute,
                    delta,
                    spec.minute_step,
                    wrap,
                    spec,
                    TimeValue::minute,
                );
                self.minute = Some(next);
            }
            TimeSegment::Second => {
                let next = step_unit(
                    self.second,
                    delta,
                    spec.second_step,
                    wrap,
                    spec,
                    TimeValue::second,
                );
                self.second = Some(next);
            }
            TimeSegment::Period => self.set_period(self.pm.map_or(delta < 0, |pm| !pm)),
        }
    }

    /// Jumps `seg` to its minimum (`to_max == false`, Home) or maximum (`to_max == true`, End).
    pub(crate) fn step_limit_segment(&mut self, seg: TimeSegment, to_max: bool, cycle: HourCycle) {
        match seg {
            TimeSegment::Hour => {
                let (lo, hi) = hour_bounds(cycle);
                self.apply_segment_number(TimeSegment::Hour, if to_max { hi } else { lo }, cycle)
            }
            TimeSegment::Minute => self.minute = Some(if to_max { 59 } else { 0 }),
            TimeSegment::Second => self.second = Some(if to_max { 59 } else { 0 }),
            TimeSegment::Period => self.set_period(to_max),
        }
    }

    /// Formats the visible text and placeholder flag for `seg`, reflecting any in-progress digit
    /// buffer `typing`.
    pub(super) fn format_segment(
        &self,
        seg: TimeSegment,
        cycle: HourCycle,
        typing: Option<(u32, u8)>,
        labels: Option<&DateLabels>,
    ) -> FormattedSegment {
        let typed = typing.map(|(buf, _)| buf);
        match seg {
            TimeSegment::Hour => {
                let shown = self.hour.map(|h| match cycle {
                    HourCycle::H24 => h,
                    HourCycle::H12 => {
                        TimeValue::new(h, 0, 0)
                            .unwrap_or(TimeValue::MIDNIGHT)
                            .hour12()
                            .0
                    }
                });
                let (lo, hi) = hour_bounds(cycle);
                numeric_segment(typed.or(shown.map(u32::from)), f64::from(lo), f64::from(hi), labels)
            }
            TimeSegment::Minute => {
                numeric_segment(typed.or(self.minute.map(u32::from)), 0.0, 59.0, labels)
            }
            TimeSegment::Second => {
                numeric_segment(typed.or(self.second.map(u32::from)), 0.0, 59.0, labels)
            }
            TimeSegment::Period => {
                let period = self.pm.map(|pm| {
                    if pm {
                        labels.map_or("PM", DateLabels::pm_label)
                    } else {
                        labels.map_or("AM", DateLabels::am_label)
                    }
                });
                FormattedSegment {
                    display: period
                        .unwrap_or_else(|| labels.map_or("--", DateLabels::time_placeholder_text))
                        .to_owned(),
                    placeholder: period.is_none(),
                    range: None,
                    a11y_value: period
                        .unwrap_or_else(|| labels.map_or("empty", DateLabels::empty_value))
                        .to_owned(),
                }
            }
        }
    }

    pub(super) fn apply_step_and_clamp(
        &mut self,
        seg: TimeSegment,
        delta: i32,
        spec: &TimeSpec,
    ) -> (Change<TimeValue>, Option<TimeValue>) {
        apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
        self.step_time_segment(seg, delta, spec, spec.is_bounded());
        self.clamp_and_sync(spec)
    }

    pub(super) fn apply_limit_and_clamp(
        &mut self,
        seg: TimeSegment,
        to_max: bool,
        spec: &TimeSpec,
    ) -> (Change<TimeValue>, Option<TimeValue>) {
        apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
        self.step_limit_segment(seg, to_max, spec.cycle);
        self.clamp_and_sync(spec)
    }

    pub(super) fn apply_a11y_set(
        &mut self,
        seg: TimeSegment,
        target: f64,
        spec: &TimeSpec,
    ) -> Option<(Change<TimeValue>, Option<TimeValue>)> {
        if !target.is_finite() {
            return None;
        }
        apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
        let rounded = target.round().max(0.0) as u32;
        self.apply_segment_number(seg, rounded, spec.cycle);
        Some(self.clamp_and_sync(spec))
    }

    /// Clamps complete slots into `[min, max]` when bounded, then re-syncs the accepted value.
    fn clamp_and_sync(&mut self, spec: &TimeSpec) -> (Change<TimeValue>, Option<TimeValue>) {
        if spec.is_bounded()
            && let Some(t) = self.assembled(spec)
        {
            self.load_slots(Some(spec.clamp(t)));
        }
        let changed = self.sync_after_edit(spec);
        (changed, self.value)
    }
}

const fn hour_bounds(cycle: HourCycle) -> (u32, u32) {
    match cycle {
        HourCycle::H24 => (0, 23),
        HourCycle::H12 => (1, 12),
    }
}

/// Formats a two-digit numeric segment (`shown`), or a `--` placeholder when empty.
fn numeric_segment(
    shown: Option<u32>,
    min: f64,
    max: f64,
    labels: Option<&DateLabels>,
) -> FormattedSegment {
    match shown {
        Some(n) => {
            let disp = format!("{n:02}");
            FormattedSegment {
                display: disp.clone(),
                placeholder: false,
                range: Some((f64::from(n), min, max, 1.0)),
                a11y_value: disp,
            }
        }
        None => FormattedSegment {
            display: labels.map_or("--", DateLabels::time_placeholder_text).to_owned(),
            placeholder: true,
            range: Some((min, min, max, 1.0)),
            a11y_value: labels.map_or("empty", DateLabels::empty_value).to_owned(),
        },
    }
}

/// Steps a minute or second slot by `delta` (`±10` jumps by at least 10), seeding an empty slot
/// from `spec`'s bound via `unit`.
fn step_unit(
    cur: Option<u8>,
    delta: i32,
    step: u8,
    wrap: bool,
    spec: &TimeSpec,
    unit: fn(TimeValue) -> u8,
) -> u8 {
    let step_sz = i32::from(step);
    let (d, sz) = match delta {
        10 => (1, step_sz.max(10)),
        -10 => (-1, step_sz.max(10)),
        d => (d, step_sz),
    };
    match cur {
        Some(v) => step_segment(v as i32, d, 0, 59, sz, wrap) as u8,
        None => default_empty_unit(d, spec.min.map(unit), spec.max.map(unit), sz),
    }
}

fn default_empty_hour(delta: i32, spec: &TimeSpec) -> u8 {
    if delta >= 0 {
        spec.min.map_or(0, TimeValue::hour)
    } else {
        spec.max.map_or(23, TimeValue::hour)
    }
}

fn default_empty_unit(delta: i32, min_v: Option<u8>, max_v: Option<u8>, step_sz: i32) -> u8 {
    if delta >= 0 {
        min_v.unwrap_or(0)
    } else {
        max_v.unwrap_or_else(|| ((59 / step_sz) * step_sz) as u8)
    }
}
