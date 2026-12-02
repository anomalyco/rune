//! State container and segment-editing operations for [`DateTimeField`](super::DateTimeField).

use super::TimeFieldState;
use super::machine::{DateSegment, DateTimeSegment, DateTimeSpec, EditEvent, EditPhase, step, step_segment};
use super::segment_ui::{FormattedSegment, next_field_id};
use super::value::{DateTimeValue, DateValue, MAX_YEAR, MIN_YEAR, TimeValue, clamp_year};
use crate::controls::date_picker::{DatePickerState, DatePopoverPhase};

/// Default reference year used when stepping an empty year segment with `Up`/`Down`.
const DEFAULT_STEP_YEAR: i32 = 2026;

/// State for an editable [`DateTimeField`](super::DateTimeField): holds the validated [`DateTimeValue`] (`None` when
/// empty or incomplete), date segment drafts, an embedded [`TimeFieldState`], and the active
/// segment / digit-entry state machine.
#[derive(Clone, Debug)]
pub struct DateTimeFieldState {
    pub(super) id: u64,
    value: Option<DateTimeValue>,
    year: Option<i32>,
    month: Option<u8>,
    day: Option<u8>,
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
            year: None,
            month: None,
            day: None,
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
        DateValue::new(self.year?, self.month?, self.day?)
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
                self.year = Some(dt.date().year());
                self.month = Some(dt.date().month());
                self.day = Some(dt.date().day());
                self.time.set_value(Some(dt.time()));
            }
            None => {
                self.year = None;
                self.month = None;
                self.day = None;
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
        match date {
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

    pub(super) fn assembled(&self, spec: &DateTimeSpec) -> Option<DateTimeValue> {
        let d = DateValue::new(self.year?, self.month?, self.day?)?;
        let t = self.time.assembled(&spec.time)?;
        Some(DateTimeValue::new(d, t))
    }

    pub(super) fn sync_slots_from(&mut self, dt: DateTimeValue) {
        self.year = Some(dt.date().year());
        self.month = Some(dt.date().month());
        self.day = Some(dt.date().day());
        self.time.set_value(Some(dt.time()));
    }

    pub(super) fn sync_after_edit(&mut self, spec: &DateTimeSpec) -> Option<Option<DateTimeValue>> {
        if let Some(t) = self.time.assembled(&spec.time) {
            self.time.set_value(Some(t));
        }
        match self.assembled(spec) {
            Some(dt) => {
                if spec.in_bounds(dt) {
                    self.out_of_range = false;
                    let changed = self.value != Some(dt);
                    self.value = Some(dt);
                    changed.then_some(Some(dt))
                } else {
                    self.out_of_range = true;
                    None
                }
            }
            None => {
                self.out_of_range = !spec.allow_empty && self.value.is_some();
                if spec.allow_empty && self.value.is_some() {
                    self.value = None;
                    Some(None)
                } else {
                    None
                }
            }
        }
    }

    pub(super) fn commit(&mut self, spec: &DateTimeSpec) -> (Option<Option<DateTimeValue>>, Option<DateTimeValue>) {
        if let Some(seg) = self.phase.active_segment() {
            let _ = step(&mut self.phase, EditEvent::Settled(seg));
        }
        let next = match self.assembled(spec) {
            Some(dt) => Some(spec.clamp(dt)),
            None if spec.allow_empty => None,
            None => self.value.map(|v| spec.clamp(v)),
        };
        let changed = (self.value != next).then_some(next);
        if let Some(dt) = next {
            self.sync_slots_from(dt);
        } else if !spec.allow_empty {
            self.year = None;
            self.month = None;
            self.day = None;
            self.time.clear_slots();
        }
        self.value = next;
        self.out_of_range = false;
        (changed, next)
    }

    pub(super) fn apply_segment_number(&mut self, seg: DateTimeSegment, val: u32, spec: &DateTimeSpec) {
        match seg {
            DateTimeSegment::Date(DateSegment::Year) => {
                self.year = Some(clamp_year(val as i32));
                self.clamp_day_to_month();
            }
            DateTimeSegment::Date(DateSegment::Month) => {
                self.month = Some(val.clamp(1, 12) as u8);
                self.clamp_day_to_month();
            }
            DateTimeSegment::Date(DateSegment::Day) => {
                let max_d = u32::from(self.max_day_for_current());
                self.day = Some(val.clamp(1, max_d) as u8);
            }
            DateTimeSegment::Time(tseg) => {
                self.time.apply_segment_number(tseg, val, spec.time.cycle);
            }
        }
    }

    pub(super) fn clear_segment(&mut self, seg: DateTimeSegment, spec: &DateTimeSpec) {
        match seg {
            DateTimeSegment::Date(DateSegment::Year) => {
                self.year = if spec.allow_empty { None } else { Some(DEFAULT_STEP_YEAR) };
                self.clamp_day_to_month();
            }
            DateTimeSegment::Date(DateSegment::Month) => {
                self.month = if spec.allow_empty { None } else { Some(1) };
                self.clamp_day_to_month();
            }
            DateTimeSegment::Date(DateSegment::Day) => {
                self.day = if spec.allow_empty { None } else { Some(1) };
            }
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
    ) -> (Option<Option<DateTimeValue>>, Option<DateTimeValue>) {
        let _ = step(&mut self.phase, EditEvent::Settled(seg));
        let wrap = !spec.is_bounded();
        match seg {
            DateTimeSegment::Date(DateSegment::Year) => {
                let base = self.year.unwrap_or_else(|| {
                    spec.min.map_or(DEFAULT_STEP_YEAR, |dt| dt.date().year())
                });
                self.year = Some(step_segment(base, delta, MIN_YEAR, MAX_YEAR, 1, false));
                self.clamp_day_to_month();
            }
            DateTimeSegment::Date(DateSegment::Month) => {
                let eff = match delta {
                    10 => 3,
                    -10 => -3,
                    d => d,
                };
                let next = match self.month {
                    Some(m) => step_segment(i32::from(m), eff, 1, 12, 1, wrap) as u8,
                    None => if eff >= 0 { spec.min.map_or(1, |dt| dt.date().month()) } else { spec.max.map_or(12, |dt| dt.date().month()) },
                };
                self.month = Some(next);
                self.clamp_day_to_month();
            }
            DateTimeSegment::Date(DateSegment::Day) => {
                let max_d = i32::from(self.max_day_for_current());
                let eff = match delta {
                    10 => 7,
                    -10 => -7,
                    d => d,
                };
                let next = match self.day {
                    Some(d) => step_segment(i32::from(d), eff, 1, max_d, 1, wrap) as u8,
                    None => if eff >= 0 { spec.min.map_or(1, |dt| dt.date().day()) } else { spec.max.map_or(max_d as u8, |dt| dt.date().day()) },
                };
                self.day = Some(next);
            }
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
    ) -> (Option<Option<DateTimeValue>>, Option<DateTimeValue>) {
        let _ = step(&mut self.phase, EditEvent::Settled(seg));
        match seg {
            DateTimeSegment::Date(DateSegment::Year) => {
                let target = if to_max {
                    spec.max.map_or(MAX_YEAR, |dt| dt.date().year())
                } else {
                    spec.min.map_or(MIN_YEAR, |dt| dt.date().year())
                };
                self.year = Some(target);
                self.clamp_day_to_month();
            }
            DateTimeSegment::Date(DateSegment::Month) => {
                self.month = Some(if to_max { 12 } else { 1 });
                self.clamp_day_to_month();
            }
            DateTimeSegment::Date(DateSegment::Day) => {
                let max_d = self.max_day_for_current();
                self.day = Some(if to_max { max_d } else { 1 });
            }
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
    ) -> Option<(Option<Option<DateTimeValue>>, Option<DateTimeValue>)> {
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
                match self.year {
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
                match self.month {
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
                match self.day {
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
