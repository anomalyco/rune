//! State container and segment-editing operations for [`TimeField`](super::TimeField).

use super::machine::{
    Change, FormattedSegment, SegmentEditEvent, SegmentEditPhase, TimeSegment, TimeSpec,
    apply_no_effect, next_field_id, step_segment,
};
use super::value::{HourCycle, TimeValue};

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
    pub(crate) phase: SegmentEditPhase<TimeSegment>,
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
            phase: SegmentEditPhase::Idle,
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
        match value {
            Some(t) => {
                self.hour = Some(t.hour());
                self.minute = Some(t.minute());
                self.second = Some(t.second());
                self.pm = Some(t.is_pm());
            }
            None => {
                self.hour = None;
                self.minute = None;
                self.second = None;
                self.pm = None;
            }
        }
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
        self.hour = None;
        self.minute = None;
        self.second = None;
        self.pm = None;
        self.out_of_range = false;
    }

    /// Assembles a complete [`TimeValue`] from the current segment slots if all required parts
    /// for `spec` are present.
    pub(crate) fn assembled(&self, spec: &TimeSpec) -> Option<TimeValue> {
        let h = self.hour?;
        let m = self.minute?;
        let s = if spec.show_seconds { self.second? } else { self.second.unwrap_or(0) };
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
        if let Some(t) = next {
            self.hour = Some(t.hour());
            self.minute = Some(t.minute());
            self.second = Some(t.second());
            self.pm = Some(t.is_pm());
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
            TimeSegment::Minute => {
                self.minute = Some(val.min(59) as u8);
            }
            TimeSegment::Second => {
                self.second = Some(val.min(59) as u8);
            }
            TimeSegment::Period => {
                self.set_period(val != 0);
            }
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
            TimeSegment::Minute => {
                self.minute = if allow_empty { None } else { Some(0) };
            }
            TimeSegment::Second => {
                self.second = if allow_empty { None } else { Some(0) };
            }
            TimeSegment::Period => {
                if allow_empty {
                    self.pm = None;
                } else {
                    self.set_period(false);
                }
            }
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
                    }
                    (HourCycle::H12, false) => {
                        let pm = self.pm.unwrap_or(false);
                        let next12 = match self.hour {
                            Some(h) => {
                                let (h12, _) =
                                    TimeValue::new(h, 0, 0).unwrap_or(TimeValue::MIDNIGHT).hour12();
                                step_segment(h12 as i32, eff_delta, 1, 12, 1, true) as u8
                            }
                            None => {
                                if eff_delta >= 0 {
                                    12
                                } else {
                                    11
                                }
                            }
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
                let step_sz = i32::from(spec.minute_step);
                let (d, sz) = match delta {
                    10 => (1, step_sz.max(10)),
                    -10 => (-1, step_sz.max(10)),
                    d => (d, step_sz),
                };
                let next = match self.minute {
                    Some(m) => step_segment(m as i32, d, 0, 59, sz, wrap) as u8,
                    None => default_empty_unit(
                        d,
                        spec.min.map(TimeValue::minute),
                        spec.max.map(TimeValue::minute),
                        sz,
                    ),
                };
                self.minute = Some(next);
            }
            TimeSegment::Second => {
                let step_sz = i32::from(spec.second_step);
                let (d, sz) = match delta {
                    10 => (1, step_sz.max(10)),
                    -10 => (-1, step_sz.max(10)),
                    d => (d, step_sz),
                };
                let next = match self.second {
                    Some(s) => step_segment(s as i32, d, 0, 59, sz, wrap) as u8,
                    None => default_empty_unit(
                        d,
                        spec.min.map(TimeValue::second),
                        spec.max.map(TimeValue::second),
                        sz,
                    ),
                };
                self.second = Some(next);
            }
            TimeSegment::Period => {
                let next_pm = match self.pm {
                    Some(pm) => !pm,
                    None => delta < 0,
                };
                self.set_period(next_pm);
            }
        }
    }

    /// Jumps `seg` to its minimum (`to_max == false`, Home) or maximum (`to_max == true`, End).
    pub(crate) fn step_limit_segment(&mut self, seg: TimeSegment, to_max: bool, cycle: HourCycle) {
        match seg {
            TimeSegment::Hour => match cycle {
                HourCycle::H24 => self.apply_segment_number(
                    TimeSegment::Hour,
                    if to_max { 23 } else { 0 },
                    cycle,
                ),
                HourCycle::H12 => self.apply_segment_number(
                    TimeSegment::Hour,
                    if to_max { 12 } else { 1 },
                    cycle,
                ),
            },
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
    ) -> FormattedSegment {
        match seg {
            TimeSegment::Hour => {
                let (min, max) = match cycle {
                    HourCycle::H24 => (0.0, 23.0),
                    HourCycle::H12 => (1.0, 12.0),
                };
                if let Some((buf, _)) = typing {
                    let disp = format!("{buf:02}");
                    return FormattedSegment {
                        display: disp.clone(),
                        placeholder: false,
                        range: Some((f64::from(buf), min, max, 1.0)),
                        a11y_value: disp,
                    };
                }
                match self.hour {
                    Some(h) => {
                        let num = match cycle {
                            HourCycle::H24 => h,
                            HourCycle::H12 => {
                                TimeValue::new(h, 0, 0).unwrap_or(TimeValue::MIDNIGHT).hour12().0
                            }
                        };
                        let disp = format!("{num:02}");
                        FormattedSegment {
                            display: disp.clone(),
                            placeholder: false,
                            range: Some((f64::from(num), min, max, 1.0)),
                            a11y_value: disp,
                        }
                    }
                    None => FormattedSegment {
                        display: "--".to_owned(),
                        placeholder: true,
                        range: Some((min, min, max, 1.0)),
                        a11y_value: "empty".to_owned(),
                    },
                }
            }
            TimeSegment::Minute => {
                if let Some((buf, _)) = typing {
                    let disp = format!("{buf:02}");
                    return FormattedSegment {
                        display: disp.clone(),
                        placeholder: false,
                        range: Some((f64::from(buf), 0.0, 59.0, 1.0)),
                        a11y_value: disp,
                    };
                }
                match self.minute {
                    Some(m) => {
                        let disp = format!("{m:02}");
                        FormattedSegment {
                            display: disp.clone(),
                            placeholder: false,
                            range: Some((f64::from(m), 0.0, 59.0, 1.0)),
                            a11y_value: disp,
                        }
                    }
                    None => FormattedSegment {
                        display: "--".to_owned(),
                        placeholder: true,
                        range: Some((0.0, 0.0, 59.0, 1.0)),
                        a11y_value: "empty".to_owned(),
                    },
                }
            }
            TimeSegment::Second => {
                if let Some((buf, _)) = typing {
                    let disp = format!("{buf:02}");
                    return FormattedSegment {
                        display: disp.clone(),
                        placeholder: false,
                        range: Some((f64::from(buf), 0.0, 59.0, 1.0)),
                        a11y_value: disp,
                    };
                }
                match self.second {
                    Some(s) => {
                        let disp = format!("{s:02}");
                        FormattedSegment {
                            display: disp.clone(),
                            placeholder: false,
                            range: Some((f64::from(s), 0.0, 59.0, 1.0)),
                            a11y_value: disp,
                        }
                    }
                    None => FormattedSegment {
                        display: "--".to_owned(),
                        placeholder: true,
                        range: Some((0.0, 0.0, 59.0, 1.0)),
                        a11y_value: "empty".to_owned(),
                    },
                }
            }
            TimeSegment::Period => match self.pm {
                Some(true) => FormattedSegment {
                    display: "PM".to_owned(),
                    placeholder: false,
                    range: None,
                    a11y_value: "PM".to_owned(),
                },
                Some(false) => FormattedSegment {
                    display: "AM".to_owned(),
                    placeholder: false,
                    range: None,
                    a11y_value: "AM".to_owned(),
                },
                None => FormattedSegment {
                    display: "--".to_owned(),
                    placeholder: true,
                    range: None,
                    a11y_value: "empty".to_owned(),
                },
            },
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
        if spec.is_bounded() && let Some(t) = self.assembled(spec) {
            let clamped = spec.clamp(t);
            self.hour = Some(clamped.hour());
            self.minute = Some(clamped.minute());
            self.second = Some(clamped.second());
            self.pm = Some(clamped.is_pm());
        }
        let changed = self.sync_after_edit(spec);
        (changed, self.value)
    }

    pub(super) fn apply_limit_and_clamp(
        &mut self,
        seg: TimeSegment,
        to_max: bool,
        spec: &TimeSpec,
    ) -> (Change<TimeValue>, Option<TimeValue>) {
        apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
        self.step_limit_segment(seg, to_max, spec.cycle);
        if spec.is_bounded() && let Some(t) = self.assembled(spec) {
            let clamped = spec.clamp(t);
            self.hour = Some(clamped.hour());
            self.minute = Some(clamped.minute());
            self.second = Some(clamped.second());
            self.pm = Some(clamped.is_pm());
        }
        let changed = self.sync_after_edit(spec);
        (changed, self.value)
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
        if spec.is_bounded() && let Some(t) = self.assembled(spec) {
            let clamped = spec.clamp(t);
            self.hour = Some(clamped.hour());
            self.minute = Some(clamped.minute());
            self.second = Some(clamped.second());
            self.pm = Some(clamped.is_pm());
        }
        let changed = self.sync_after_edit(spec);
        Some((changed, self.value))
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
