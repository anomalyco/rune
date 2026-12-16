//! State container and segment-editing operations for [`DateTimeField`](super::DateTimeField).

use super::labels::DateLabels;
use super::machine::{
    Change, DateSegment, DateTimeSegment, DateTimeSpec, FormattedSegment, SegmentEditEvent,
    SegmentEditPhase, apply_no_effect, next_field_id,
};
use super::picker_state::{DatePickerState, DatePopoverPhase};
use super::slots::DateSlots;
use super::time_state::TimeFieldState;
use super::value::{DateTimeValue, DateValue, TimeValue};
use super::wiring::PasteSlot;

/// State for an editable [`DateTimeField`](super::DateTimeField): holds the validated
/// [`DateTimeValue`] (`None` when empty or incomplete), date segment drafts, an embedded
/// [`TimeFieldState`], and the active segment / digit-entry state machine.
#[derive(Clone, Debug)]
pub struct DateTimeFieldState {
    pub(crate) id: u64,
    value: Option<DateTimeValue>,
    slots: DateSlots,
    pub(crate) time: TimeFieldState,
    pub(crate) phase: SegmentEditPhase<DateTimeSegment>,
    pub(crate) popover: DatePopoverPhase,
    pub(crate) paste: PasteSlot,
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
            phase: SegmentEditPhase::Idle,
            popover: DatePopoverPhase::Closed,
            paste: PasteSlot::default(),
            out_of_range: false,
        };
        s.set_value(value);
        s
    }

    /// Creates an empty state (`value() == None`).
    pub fn empty() -> DateTimeFieldState {
        DateTimeFieldState::new(None)
    }

    /// Unique per-instance identifier used to build default segment keys (`"datetime-{id}-..."`).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The last accepted valid [`DateTimeValue`] (`None` when empty or incomplete).
    pub fn value(&self) -> Option<DateTimeValue> {
        self.value
    }

    /// Current draft value stored in `segment`, or `None` if that segment is still empty.
    pub fn draft(&self, segment: DateTimeSegment) -> Option<u32> {
        match segment {
            DateTimeSegment::Date(seg) => self.slots.draft(seg),
            DateTimeSegment::Time(seg) => self.time.draft(seg),
        }
    }

    /// Current draft value stored in date `segment`, or `None` if that segment is still empty.
    pub fn date_draft(&self, segment: DateSegment) -> Option<u32> {
        self.slots.draft(segment)
    }

    /// Current draft year slot, if entered.
    pub fn year(&self) -> Option<i32> {
        self.slots.year
    }

    /// Current draft month slot (`1..=12`), if entered.
    pub fn month(&self) -> Option<u8> {
        self.slots.month
    }

    /// Current draft day slot (`1..=31`), if entered.
    pub fn day(&self) -> Option<u8> {
        self.slots.day
    }

    /// Whether any date or time segment currently holds a draft value or an active in-progress
    /// digit buffer.
    pub fn has_draft(&self) -> bool {
        self.slots.has_any()
            || self.time.has_draft()
            || matches!(self.phase, SegmentEditPhase::Typing { .. })
    }

    /// The current complete [`DateValue`], if year, month, and day are all filled.
    pub fn date(&self) -> Option<DateValue> {
        self.slots.assembled()
    }

    /// The current complete [`TimeValue`], if all required time segments are filled.
    pub fn time(&self) -> Option<TimeValue> {
        self.time.value().or_else(|| {
            TimeValue::new(
                self.time.hour_raw()?,
                self.time.minute_raw()?,
                self.time.second_raw().unwrap_or(0),
            )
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

    /// Current segment focus / multi-digit typing phase.
    pub fn phase(&self) -> SegmentEditPhase<DateTimeSegment> {
        self.phase
    }

    /// Whether the current edited date-time lies outside configured `min`/`max` bounds before
    /// commit.
    pub fn is_invalid(&self) -> bool {
        self.out_of_range
    }

    /// Whether the built-in calendar popover is open.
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
            apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
        }
    }

    /// Updates only the date portion (for example from a calendar popover pick), preserving the
    /// entered time, settling any active typing buffer, and recomputing [`Self::value`].
    pub fn set_date(&mut self, date: Option<DateValue>) {
        self.slots = DateSlots::from_option(date);
        self.value = self.date().zip(self.time()).map(|(d, t)| DateTimeValue::new(d, t));
        self.out_of_range = false;
        if let Some(picker) = self.popover.picker_mut() {
            picker.set_selected(date);
        }
        if let Some(seg) = self.phase.active_segment() {
            apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
        }
    }

    /// Updates only the time portion, preserving the entered date, settling any active typing
    /// buffer, and recomputing [`Self::value`].
    pub fn set_time(&mut self, time: Option<TimeValue>) {
        self.time.set_value(time);
        self.value = self.date().zip(time).map(|(d, t)| DateTimeValue::new(d, t));
        self.out_of_range = false;
        if let Some(seg) = self.phase.active_segment() {
            apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
        }
    }

    pub(crate) fn max_day_for_current(&self) -> u8 {
        self.slots.max_day()
    }

    pub(crate) fn assembled(&self, spec: &DateTimeSpec) -> Option<DateTimeValue> {
        let d = self.slots.assembled()?;
        let t = self.time.assembled(&spec.time)?;
        Some(DateTimeValue::new(d, t))
    }

    pub(crate) fn sync_slots_from(&mut self, dt: DateTimeValue) {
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

    pub(super) fn commit(
        &mut self,
        spec: &DateTimeSpec,
    ) -> (Change<DateTimeValue>, Option<DateTimeValue>) {
        if let Some(seg) = self.phase.active_segment() {
            apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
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

    pub(super) fn apply_segment_number(
        &mut self,
        seg: DateTimeSegment,
        val: u32,
        spec: &DateTimeSpec,
    ) {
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
        apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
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
        apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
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
        apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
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
        labels: Option<&DateLabels>,
    ) -> FormattedSegment {
        let typing = self.phase.typing_for(seg);
        match seg {
            DateTimeSegment::Date(dseg) => {
                self.slots.format_segment(dseg, typing, &spec.format, labels)
            }
            DateTimeSegment::Time(tseg) => {
                self.time.format_segment(tseg, spec.time.cycle, typing, labels)
            }
        }
    }
}
