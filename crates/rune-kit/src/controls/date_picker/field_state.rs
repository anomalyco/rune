//! State container and segment-editing operations for [`DateField`](super::DateField).

use super::calendar::DateConstraints;
use super::state::{DatePickerState, DatePopoverPhase};
use crate::controls::time_field::{DateSlots, machine::{Change, DateSegment, EditEvent, EditPhase, step}};
use crate::controls::time_field::segment_ui::{FormattedSegment, next_field_id};
use crate::controls::time_field::value::{MAX_YEAR, MIN_YEAR};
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
    slots: DateSlots,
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
            slots: DateSlots::default(),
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
        self.slots = DateSlots::from_option(value);
        self.out_of_range = false;
        if let Some(picker) = self.popover.picker_mut() {
            picker.set_selected(value);
        }
        if let Some(seg) = self.phase.active_segment() {
            let _ = step(&mut self.phase, EditEvent::Settled(seg));
        }
    }

    pub(crate) fn max_day_for_current(&self) -> u8 {
        self.slots.max_day()
    }

    fn assembled(&self) -> Option<DateValue> {
        self.slots.assembled()
    }

    fn sync_slots_from(&mut self, d: DateValue) {
        self.slots.sync_from(d);
    }

    pub(crate) fn sync_after_edit(&mut self, spec: &DateSpec) -> Change<DateValue> {
        let previous = self.value;
        match self.assembled() {
            Some(d) => {
                if !spec.constraints.is_disabled(d) {
                    self.out_of_range = false;
                    self.value = Some(d);
                    if let Some(picker) = self.popover.picker_mut() {
                        picker.set_selected(Some(d));
                    }
                    Change::between(previous, Some(d))
                } else {
                    self.out_of_range = true;
                    Change::Unchanged
                }
            }
            None => {
                self.out_of_range = !spec.allow_empty && self.value.is_some();
                if spec.allow_empty && self.value.is_some() {
                    self.value = None;
                    if let Some(picker) = self.popover.picker_mut() {
                        picker.set_selected(None);
                    }
                    Change::Cleared
                } else {
                    Change::Unchanged
                }
            }
        }
    }

    pub(crate) fn commit(&mut self, spec: &DateSpec) -> (Change<DateValue>, Option<DateValue>) {
        if let Some(seg) = self.phase.active_segment() {
            let _ = step(&mut self.phase, EditEvent::Settled(seg));
        }
        let next = match self.assembled() {
            Some(d) => {
                let clamped = spec.constraints.clamp(d);
                if spec.constraints.is_disabled(clamped) {
                    self.sync_slots_from(clamped);
                    self.out_of_range = true;
                    return (Change::Unchanged, self.value);
                }
                Some(clamped)
            }
            None if spec.allow_empty => None,
            None => self.value.map(|v| spec.constraints.clamp(v)),
        };
        let changed = Change::between(self.value, next);
        if let Some(d) = next {
            self.sync_slots_from(d);
        } else if !spec.allow_empty {
            self.slots.clear();
        }
        self.value = next;
        self.out_of_range = false;
        if let Some(picker) = self.popover.picker_mut() {
            picker.set_selected(next);
        }
        (changed, next)
    }

    pub(crate) fn apply_segment_number(&mut self, seg: DateSegment, val: u32) {
        self.slots.apply_segment_number(seg, val);
    }

    pub(crate) fn clear_segment(&mut self, seg: DateSegment, allow_empty: bool) {
        self.slots.clear_segment(seg, allow_empty);
    }

    pub(crate) fn apply_step_and_clamp(
        &mut self,
        seg: DateSegment,
        delta: i32,
        spec: &DateSpec,
    ) -> (Change<DateValue>, Option<DateValue>) {
        let _ = step(&mut self.phase, EditEvent::Settled(seg));
        self.slots.step_segment(
            seg,
            delta,
            spec.constraints.min,
            spec.constraints.max,
            !spec.constraints.is_bounded(),
        );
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
    ) -> (Change<DateValue>, Option<DateValue>) {
        let _ = step(&mut self.phase, EditEvent::Settled(seg));
        self.slots.limit_segment(seg, to_max, spec.constraints.min, spec.constraints.max);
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
    ) -> Option<(Change<DateValue>, Option<DateValue>)> {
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
                match self.slots.year {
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
                match self.slots.month {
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
                match self.slots.day {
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
