//! State container and segment-editing operations for [`DateField`](super::DateField).

use super::calendar::DateConstraints;
use super::state::{DatePickerState, DatePopoverPhase};
use crate::controls::time_field::machine::{DateSegment, EditEvent, EditPhase, step, step_segment};
use crate::controls::time_field::segment_ui::{FormattedSegment, next_field_id};
use crate::controls::time_field::value::{MAX_YEAR, MIN_YEAR, clamp_year};
use crate::{DateOrder, DateValue};

/// Default reference year used when stepping an empty year segment with `Up`/`Down`.
const DEFAULT_STEP_YEAR: i32 = 2026;

/// Sanitized configuration shared by [`DateField`](super::DateField) handlers.
#[derive(Clone)]
pub(crate) struct DateSpec {
    pub order: DateOrder,
    pub constraints: DateConstraints,
    pub allow_empty: bool,
}

/// State for an editable [`DateField`](super::DateField): holds the validated [`DateValue`]
/// (`None` when empty or incomplete), partial segment drafts, the active segment / digit-entry
/// state machine, and the calendar popover phase.
#[derive(Clone, Debug)]
pub struct DateFieldState {
    pub(crate) id: u64,
    value: Option<DateValue>,
    year: Option<i32>,
    month: Option<u8>,
    day: Option<u8>,
    pub(crate) phase: EditPhase<DateSegment>,
    pub(crate) popover: DatePopoverPhase,
    out_of_range: bool,
}

impl Default for DateFieldState {
    fn default() -> Self {
        DateFieldState::empty()
    }
}

impl DateFieldState {
    /// Creates state initialized to `value` (`None` for an empty field).
    pub fn new(value: Option<DateValue>) -> DateFieldState {
        let mut s = DateFieldState {
            id: next_field_id(),
            value: None,
            year: None,
            month: None,
            day: None,
            phase: EditPhase::Idle,
            popover: DatePopoverPhase::Closed,
            out_of_range: false,
        };
        s.set_value(value);
        s
    }

    /// Creates an empty state (`value() == None`).
    pub fn empty() -> DateFieldState {
        DateFieldState::new(None)
    }

    /// The last accepted valid [`DateValue`] (`None` when empty or incomplete).
    pub fn value(&self) -> Option<DateValue> {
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

    /// Whether the current edited date lies outside configured bounds or is disabled.
    pub fn is_invalid(&self) -> bool {
        self.out_of_range
    }

    /// Whether the calendar popover is currently open.
    pub fn is_picker_open(&self) -> bool {
        self.popover.is_open()
    }

    /// Current calendar popover phase.
    pub fn popover_phase(&self) -> &DatePopoverPhase {
        &self.popover
    }

    /// The open popover's [`DatePickerState`], if open.
    pub fn picker(&self) -> Option<&DatePickerState> {
        self.popover.picker()
    }

    /// Mutable access to the open popover's [`DatePickerState`], if open.
    pub fn picker_mut(&mut self) -> Option<&mut DatePickerState> {
        self.popover.picker_mut()
    }

    /// Opens the calendar popover anchored at the current value (or `fallback` / default date),
    /// returning the initial focused date.
    pub fn open_picker(&mut self, fallback: Option<DateValue>) -> DateValue {
        self.popover.open(self.value, fallback, None, None)
    }

    /// Closes the calendar popover.
    pub fn close_picker(&mut self) {
        self.popover.close();
    }

    /// Programmatically sets the date value, syncing all segments and any open picker.
    pub fn set_value(&mut self, value: Option<DateValue>) {
        self.value = value;
        match value {
            Some(d) => {
                self.year = Some(d.year());
                self.month = Some(d.month());
                self.day = Some(d.day());
            }
            None => {
                self.year = None;
                self.month = None;
                self.day = None;
            }
        }
        self.out_of_range = false;
        if let Some(picker) = self.popover.picker_mut() {
            picker.set_selected(value);
        }
        if let Some(seg) = self.phase.active_segment() {
            let _ = step(&mut self.phase, EditEvent::Settled(seg));
        }
    }

    pub(crate) fn max_day_for_current(&self) -> u8 {
        let y = self.year.unwrap_or(DEFAULT_STEP_YEAR);
        let m = self.month.unwrap_or(1);
        DateValue::days_in_month(y, m).max(28)
    }

    fn clamp_day_to_month(&mut self) {
        if let (Some(y), Some(m), Some(d)) = (self.year, self.month, self.day) {
            let max_d = DateValue::days_in_month(y, m);
            if d > max_d {
                self.day = Some(max_d);
            }
        }
    }

    fn assembled(&self) -> Option<DateValue> {
        DateValue::new(self.year?, self.month?, self.day?)
    }

    fn sync_slots_from(&mut self, d: DateValue) {
        self.year = Some(d.year());
        self.month = Some(d.month());
        self.day = Some(d.day());
    }

    pub(crate) fn sync_after_edit(&mut self, spec: &DateSpec) -> Option<Option<DateValue>> {
        match self.assembled() {
            Some(d) => {
                if !spec.constraints.is_disabled(d) {
                    self.out_of_range = false;
                    let changed = self.value != Some(d);
                    self.value = Some(d);
                    if let Some(picker) = self.popover.picker_mut() {
                        picker.set_selected(Some(d));
                    }
                    changed.then_some(Some(d))
                } else {
                    self.out_of_range = true;
                    None
                }
            }
            None => {
                self.out_of_range = !spec.allow_empty && self.value.is_some();
                if spec.allow_empty && self.value.is_some() {
                    self.value = None;
                    if let Some(picker) = self.popover.picker_mut() {
                        picker.set_selected(None);
                    }
                    Some(None)
                } else {
                    None
                }
            }
        }
    }

    pub(crate) fn commit(&mut self, spec: &DateSpec) -> (Option<Option<DateValue>>, Option<DateValue>) {
        if let Some(seg) = self.phase.active_segment() {
            let _ = step(&mut self.phase, EditEvent::Settled(seg));
        }
        let next = match self.assembled() {
            Some(d) => {
                let clamped = spec.constraints.clamp(d);
                if spec.constraints.is_disabled(clamped) {
                    self.sync_slots_from(clamped);
                    self.out_of_range = true;
                    return (None, self.value);
                }
                Some(clamped)
            }
            None if spec.allow_empty => None,
            None => self.value.map(|v| spec.constraints.clamp(v)),
        };
        let changed = (self.value != next).then_some(next);
        if let Some(d) = next {
            self.sync_slots_from(d);
        } else if !spec.allow_empty {
            self.year = None;
            self.month = None;
            self.day = None;
        }
        self.value = next;
        self.out_of_range = false;
        if let Some(picker) = self.popover.picker_mut() {
            picker.set_selected(next);
        }
        (changed, next)
    }

    pub(crate) fn apply_segment_number(&mut self, seg: DateSegment, val: u32) {
        match seg {
            DateSegment::Year => {
                self.year = Some(clamp_year(val as i32));
                self.clamp_day_to_month();
            }
            DateSegment::Month => {
                self.month = Some(val.clamp(1, 12) as u8);
                self.clamp_day_to_month();
            }
            DateSegment::Day => {
                let max_d = u32::from(self.max_day_for_current());
                self.day = Some(val.clamp(1, max_d) as u8);
            }
        }
    }

    pub(crate) fn clear_segment(&mut self, seg: DateSegment, allow_empty: bool) {
        match seg {
            DateSegment::Year => {
                self.year = if allow_empty { None } else { Some(DEFAULT_STEP_YEAR) };
                self.clamp_day_to_month();
            }
            DateSegment::Month => {
                self.month = if allow_empty { None } else { Some(1) };
                self.clamp_day_to_month();
            }
            DateSegment::Day => {
                self.day = if allow_empty { None } else { Some(1) };
            }
        }
    }

    pub(crate) fn apply_step_and_clamp(
        &mut self,
        seg: DateSegment,
        delta: i32,
        spec: &DateSpec,
    ) -> (Option<Option<DateValue>>, Option<DateValue>) {
        let _ = step(&mut self.phase, EditEvent::Settled(seg));
        let wrap = !spec.constraints.is_bounded();
        match seg {
            DateSegment::Year => {
                let base = self
                    .year
                    .unwrap_or_else(|| spec.constraints.min.map_or(DEFAULT_STEP_YEAR, DateValue::year));
                self.year = Some(step_segment(base, delta, MIN_YEAR, MAX_YEAR, 1, false));
                self.clamp_day_to_month();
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
                            spec.constraints.min.map_or(1, DateValue::month)
                        } else {
                            spec.constraints.max.map_or(12, DateValue::month)
                        }
                    }
                };
                self.month = Some(next);
                self.clamp_day_to_month();
            }
            DateSegment::Day => {
                let max_d = i32::from(self.max_day_for_current());
                let eff = match delta {
                    10 => 7,
                    -10 => -7,
                    d => d,
                };
                let next = match self.day {
                    Some(d) => step_segment(i32::from(d), eff, 1, max_d, 1, wrap) as u8,
                    None => {
                        if eff >= 0 {
                            spec.constraints.min.map_or(1, DateValue::day)
                        } else {
                            spec.constraints.max.map_or(max_d as u8, DateValue::day)
                        }
                    }
                };
                self.day = Some(next);
            }
        }
        if spec.constraints.is_bounded() && let Some(d) = self.assembled() {
            let clamped = spec.constraints.clamp(d);
            self.sync_slots_from(clamped);
        }
        let changed = self.sync_after_edit(spec);
        (changed, self.value)
    }

    pub(crate) fn apply_limit_and_clamp(
        &mut self,
        seg: DateSegment,
        to_max: bool,
        spec: &DateSpec,
    ) -> (Option<Option<DateValue>>, Option<DateValue>) {
        let _ = step(&mut self.phase, EditEvent::Settled(seg));
        match seg {
            DateSegment::Year => {
                let target = if to_max {
                    spec.constraints.max.map_or(MAX_YEAR, DateValue::year)
                } else {
                    spec.constraints.min.map_or(MIN_YEAR, DateValue::year)
                };
                self.year = Some(target);
                self.clamp_day_to_month();
            }
            DateSegment::Month => {
                self.month = Some(if to_max { 12 } else { 1 });
                self.clamp_day_to_month();
            }
            DateSegment::Day => {
                let max_d = self.max_day_for_current();
                self.day = Some(if to_max { max_d } else { 1 });
            }
        }
        if spec.constraints.is_bounded() && let Some(d) = self.assembled() {
            let clamped = spec.constraints.clamp(d);
            self.sync_slots_from(clamped);
        }
        let changed = self.sync_after_edit(spec);
        (changed, self.value)
    }

    pub(crate) fn apply_a11y_set(
        &mut self,
        seg: DateSegment,
        target: f64,
        spec: &DateSpec,
    ) -> Option<(Option<Option<DateValue>>, Option<DateValue>)> {
        if !target.is_finite() {
            return None;
        }
        let _ = step(&mut self.phase, EditEvent::Settled(seg));
        let rounded = target.round().max(0.0) as u32;
        self.apply_segment_number(seg, rounded);
        if spec.constraints.is_bounded() && let Some(d) = self.assembled() {
            let clamped = spec.constraints.clamp(d);
            self.sync_slots_from(clamped);
        }
        let changed = self.sync_after_edit(spec);
        Some((changed, self.value))
    }

    pub(crate) fn format_segment(&self, seg: DateSegment) -> FormattedSegment {
        let typing = self.phase.typing_for(seg);
        match seg {
            DateSegment::Year => {
                if let Some((buf, _)) = typing {
                    let disp = format!("{buf:04}");
                    return FormattedSegment {
                        display: disp.clone(),
                        placeholder: false,
                        range: Some((f64::from(buf), f64::from(MIN_YEAR), f64::from(MAX_YEAR), 1.0)),
                        a11y_value: disp,
                    };
                }
                match self.year {
                    Some(y) => {
                        let disp = format!("{y:04}");
                        FormattedSegment {
                            display: disp.clone(),
                            placeholder: false,
                            range: Some((f64::from(y), f64::from(MIN_YEAR), f64::from(MAX_YEAR), 1.0)),
                            a11y_value: disp,
                        }
                    }
                    None => FormattedSegment {
                        display: "----".to_owned(),
                        placeholder: true,
                        range: Some((f64::from(DEFAULT_STEP_YEAR), f64::from(MIN_YEAR), f64::from(MAX_YEAR), 1.0)),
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
                let max_d = f64::from(self.max_day_for_current());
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
