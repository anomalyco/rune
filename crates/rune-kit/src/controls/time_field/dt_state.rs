//! State container and segment-editing operations for [`DateTimeField`](super::DateTimeField).

use super::TimeFieldState;
use super::machine::{
    Change, DateSegment, DateTimeSegment, DateTimeSpec, EditEvent, EditPhase, step,
};
use super::segment_ui::{FormattedSegment, next_field_id};
use super::value::{DateTimeValue, DateValue, MAX_YEAR, MIN_YEAR, TimeValue};
use super::date_slots::DateSlots;
use crate::controls::date_picker::{DatePickerState, DatePopoverPhase};

/// Default reference year used when formatting an empty year segment.
const DEFAULT_STEP_YEAR: i32 = 2026;

/// State for an editable [`DateTimeField`](super::DateTimeField): holds the validated [`DateTimeValue`] (`None` when
/// empty or incomplete), date segment drafts, an embedded [`TimeFieldState`], and the active
/// segment / digit-entry state machine.
#[derive(Clone, Debug)]
pub struct DateTimeFieldState {
    pub(super) id: u64,
    value: Option<DateTimeValue>,
    slots: DateSlots,
    pub(super) time: TimeFieldState,
    pub(super) phase: EditPhase<DateTimeSegment>,
    pub(super) popover: DatePopoverPhase,
    out_of_range: bool,
}

impl Default for DateTimeFieldState {
    fn default() -> Self {
        DateTimeFieldState::empty()
    }
}

impl DateTimeFieldState {
    /// Creates state initialized to `value` (`None` for an empty field).
    pub fn new(value: Option<DateTimeValue>) -> DateTimeFieldState {
        let mut s = DateTimeFieldState {
            id: next_field_id(),
            value: None,
            slots: DateSlots::default(),
            time: TimeFieldState::empty(),
            phase: EditPhase::Idle,
            popover: DatePopoverPhase::Closed,
            out_of_range: false,
        };
        s.set_value(value);
        s
    }

    /// Creates an empty state (`value() == None`).
    pub fn empty() -> DateTimeFieldState {
        DateTimeFieldState::new(None)
    }

    /// The last accepted valid [`DateTimeValue`] (`None` when empty or incomplete).
    pub fn value(&self) -> Option<DateTimeValue> {
        self.value
    }

    /// The current complete [`DateValue`], if year, month, and day are all filled.
    pub fn date(&self) -> Option<DateValue> {
        self.slots.assembled()
    }

    /// The current complete [`TimeValue`], if all required time segments are filled.
    pub fn time(&self) -> Option<TimeValue> {
        self.time.value().or_else(|| {
            TimeValue::new(self.time.hour_raw()?, self.time.minute_raw()?, self.time.second_raw().unwrap_or(0))
        })
    }

    /// The embedded [`TimeFieldState`] managing the time segments.
    pub fn time_state(&self) -> &TimeFieldState {
        &self.time
    }

    /// Mutable access to the embedded [`TimeFieldState`].
    pub fn time_state_mut(&mut self) -> &mut TimeFieldState {
        &mut self.time
    }

    /// Whether the accepted value is empty (`None`).
    pub fn is_empty(&self) -> bool {
        self.value.is_none()
    }

    /// Whether any segment inside this field currently has keyboard focus.
    pub fn is_focused(&self) -> bool {
        self.phase.is_focused()
    }

    /// Whether the current edited date-time lies outside configured `min`/`max` bounds before commit.
    pub fn is_invalid(&self) -> bool {
        self.out_of_range
    }

    /// Whether the built-in calendar popover (used by [`DateTimeField::build_with_picker`](super::DateTimeField::build_with_picker)) is open.
    pub fn is_picker_open(&self) -> bool {
        self.popover.is_open()
    }

    /// Current phase of the built-in calendar popover.
    pub fn popover_phase(&self) -> &DatePopoverPhase {
        &self.popover
    }

    /// The open calendar popover's [`DatePickerState`], if open.
    pub fn picker(&self) -> Option<&DatePickerState> {
        self.popover.picker()
    }

    /// Mutable access to the open calendar popover's [`DatePickerState`], if open.
    pub fn picker_mut(&mut self) -> Option<&mut DatePickerState> {
        self.popover.picker_mut()
    }

    /// Opens the built-in calendar popover anchored at the current date (or `fallback`), returning
    /// the initial focused date.
    pub fn open_picker(&mut self, fallback: Option<DateValue>) -> DateValue {
        self.popover.open(self.date(), fallback, None, None)
    }

    /// Closes the built-in calendar popover.
    pub fn close_picker(&mut self) {
        self.popover.close();
    }

    /// Programmatically sets the combined date-time value, syncing all segments.
    pub fn set_value(&mut self, value: Option<DateTimeValue>) {
        self.value = value;
        match value {
            Some(dt) => {
                self.slots.sync_from(dt.date());
                self.time.set_value(Some(dt.time()));
            }
            None => {
                self.slots.clear();
                self.time.set_value(None);
            }
        }
        self.out_of_range = false;
        if let Some(picker) = self.popover.picker_mut() {
            picker.set_selected(value.map(DateTimeValue::date));
        }
        if let Some(seg) = self.phase.active_segment() {
            let _ = step(&mut self.phase, EditEvent::Settled(seg));
        }
    }

    /// Updates only the date portion (for example from a calendar popover pick), preserving the
    /// entered time and recomputing [`Self::value`].
    pub fn set_date(&mut self, date: Option<DateValue>) {
        self.slots = DateSlots::from_option(date);
        self.value = self.date().zip(self.time()).map(|(d, t)| DateTimeValue::new(d, t));
        self.out_of_range = false;
        if let Some(picker) = self.popover.picker_mut() {
            picker.set_selected(date);
        }
    }

    /// Updates only the time portion, preserving the entered date and recomputing [`Self::value`].
    pub fn set_time(&mut self, time: Option<TimeValue>) {
        self.time.set_value(time);
        self.value = self.date().zip(time).map(|(d, t)| DateTimeValue::new(d, t));
        self.out_of_range = false;
    }

    pub(super) fn max_day_for_current(&self) -> u8 {
        self.slots.max_day()
    }

    pub(super) fn assembled(&self, spec: &DateTimeSpec) -> Option<DateTimeValue> {
        let d = self.slots.assembled()?;
        let t = self.time.assembled(&spec.time)?;
        Some(DateTimeValue::new(d, t))
    }

    pub(super) fn sync_slots_from(&mut self, dt: DateTimeValue) {
        self.slots.sync_from(dt.date());
        self.time.set_value(Some(dt.time()));
    }

    pub(super) fn sync_after_edit(&mut self, spec: &DateTimeSpec) -> Change<DateTimeValue> {
        if let Some(t) = self.time.assembled(&spec.time) {
            self.time.set_value(Some(t));
        }
        let previous = self.value;
        match self.assembled(spec) {
            Some(dt) => {
                if spec.in_bounds(dt) {
                    self.out_of_range = false;
                    self.value = Some(dt);
                    Change::between(previous, Some(dt))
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

    pub(super) fn commit(&mut self, spec: &DateTimeSpec) -> (Change<DateTimeValue>, Option<DateTimeValue>) {
        if let Some(seg) = self.phase.active_segment() {
            let _ = step(&mut self.phase, EditEvent::Settled(seg));
        }
        let next = match self.assembled(spec) {
            Some(dt) => Some(spec.clamp(dt)),
            None if spec.allow_empty => None,
            None => self.value.map(|v| spec.clamp(v)),
        };
        let changed = Change::between(self.value, next);
        if let Some(dt) = next {
            self.sync_slots_from(dt);
        } else if !spec.allow_empty {
            self.slots.clear();
            self.time.clear_slots();
        }
        self.value = next;
        self.out_of_range = false;
        (changed, next)
    }

    pub(super) fn apply_segment_number(&mut self, seg: DateTimeSegment, val: u32, spec: &DateTimeSpec) {
        match seg {
            DateTimeSegment::Date(dseg) => self.slots.apply_segment_number(dseg, val),
            DateTimeSegment::Time(tseg) => {
                self.time.apply_segment_number(tseg, val, spec.time.cycle);
            }
        }
    }

    pub(super) fn clear_segment(&mut self, seg: DateTimeSegment, spec: &DateTimeSpec) {
        match seg {
            DateTimeSegment::Date(dseg) => self.slots.clear_segment(dseg, spec.allow_empty),
            DateTimeSegment::Time(tseg) => {
                self.time.clear_segment(tseg, spec.allow_empty, spec.time.cycle);
            }
        }
    }

    pub(super) fn apply_step_and_clamp(
        &mut self,
        seg: DateTimeSegment,
        delta: i32,
        spec: &DateTimeSpec,
    ) -> (Change<DateTimeValue>, Option<DateTimeValue>) {
        let _ = step(&mut self.phase, EditEvent::Settled(seg));
        match seg {
            DateTimeSegment::Date(dseg) => self.slots.step_segment(
                dseg,
                delta,
                spec.min.map(DateTimeValue::date),
                spec.max.map(DateTimeValue::date),
                !spec.is_bounded(),
            ),
            DateTimeSegment::Time(tseg) => {
                self.time.step_time_segment(tseg, delta, &spec.time, spec.is_bounded());
            }
        }
        if spec.is_bounded() && let Some(dt) = self.assembled(spec) {
            let clamped = spec.clamp(dt);
            self.sync_slots_from(clamped);
        }
        let changed = self.sync_after_edit(spec);
        (changed, self.value)
    }

    pub(super) fn apply_limit_and_clamp(
        &mut self,
        seg: DateTimeSegment,
        to_max: bool,
        spec: &DateTimeSpec,
    ) -> (Change<DateTimeValue>, Option<DateTimeValue>) {
        let _ = step(&mut self.phase, EditEvent::Settled(seg));
        match seg {
            DateTimeSegment::Date(dseg) => self.slots.limit_segment(
                dseg,
                to_max,
                spec.min.map(DateTimeValue::date),
                spec.max.map(DateTimeValue::date),
            ),
            DateTimeSegment::Time(tseg) => {
                self.time.step_limit_segment(tseg, to_max, spec.time.cycle);
            }
        }
        if spec.is_bounded() && let Some(dt) = self.assembled(spec) {
            let clamped = spec.clamp(dt);
            self.sync_slots_from(clamped);
        }
        let changed = self.sync_after_edit(spec);
        (changed, self.value)
    }

    pub(super) fn apply_a11y_set(
        &mut self,
        seg: DateTimeSegment,
        target: f64,
        spec: &DateTimeSpec,
    ) -> Option<(Change<DateTimeValue>, Option<DateTimeValue>)> {
        if !target.is_finite() {
            return None;
        }
        let _ = step(&mut self.phase, EditEvent::Settled(seg));
        let rounded = target.round().max(0.0) as u32;
        self.apply_segment_number(seg, rounded, spec);
        if spec.is_bounded() && let Some(dt) = self.assembled(spec) {
            let clamped = spec.clamp(dt);
            self.sync_slots_from(clamped);
        }
        let changed = self.sync_after_edit(spec);
        Some((changed, self.value))
    }

    pub(super) fn format_segment(
        &self,
        seg: DateTimeSegment,
        spec: &DateTimeSpec,
    ) -> FormattedSegment {
        let typing = self.phase.typing_for(seg);
        match seg {
            DateTimeSegment::Date(DateSegment::Year) => {
                if let Some((buf, _)) = typing {
                    let disp = format!("{buf:04}");
                    return FormattedSegment { display: disp.clone(), placeholder: false, range: Some((f64::from(buf), f64::from(MIN_YEAR), f64::from(MAX_YEAR), 1.0)), a11y_value: disp };
                }
                match self.slots.year {
                    Some(y) => {
                        let disp = format!("{y:04}");
                        FormattedSegment { display: disp.clone(), placeholder: false, range: Some((f64::from(y), f64::from(MIN_YEAR), f64::from(MAX_YEAR), 1.0)), a11y_value: disp }
                    }
                    None => FormattedSegment { display: "----".to_owned(), placeholder: true, range: Some((f64::from(DEFAULT_STEP_YEAR), f64::from(MIN_YEAR), f64::from(MAX_YEAR), 1.0)), a11y_value: "empty".to_owned() },
                }
            }
            DateTimeSegment::Date(DateSegment::Month) => {
                if let Some((buf, _)) = typing {
                    let disp = format!("{buf:02}");
                    return FormattedSegment { display: disp.clone(), placeholder: false, range: Some((f64::from(buf), 1.0, 12.0, 1.0)), a11y_value: disp };
                }
                match self.slots.month {
                    Some(m) => {
                        let disp = format!("{m:02}");
                        FormattedSegment { display: disp.clone(), placeholder: false, range: Some((f64::from(m), 1.0, 12.0, 1.0)), a11y_value: disp }
                    }
                    None => FormattedSegment { display: "--".to_owned(), placeholder: true, range: Some((1.0, 1.0, 12.0, 1.0)), a11y_value: "empty".to_owned() },
                }
            }
            DateTimeSegment::Date(DateSegment::Day) => {
                let max_d = f64::from(self.max_day_for_current());
                if let Some((buf, _)) = typing {
                    let disp = format!("{buf:02}");
                    return FormattedSegment { display: disp.clone(), placeholder: false, range: Some((f64::from(buf), 1.0, max_d, 1.0)), a11y_value: disp };
                }
                match self.slots.day {
                    Some(d) => {
                        let disp = format!("{d:02}");
                        FormattedSegment { display: disp.clone(), placeholder: false, range: Some((f64::from(d), 1.0, max_d, 1.0)), a11y_value: disp }
                    }
                    None => FormattedSegment { display: "--".to_owned(), placeholder: true, range: Some((1.0, 1.0, max_d, 1.0)), a11y_value: "empty".to_owned() },
                }
            }
            DateTimeSegment::Time(tseg) => self.time.format_segment(tseg, spec.time.cycle, typing),
        }
    }
}
