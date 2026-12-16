//! State container and segment-editing operations for [`DateField`](super::DateField).

use super::labels::DateLabels;
use super::machine::{
    Change, DateSegment, DateSpec, FormattedSegment, SegmentEditEvent, SegmentEditPhase,
    apply_no_effect, next_field_id,
};
use super::picker_state::{DatePickerState, DatePopoverPhase};
use super::slots::DateSlots;
use super::value::{DateFieldFormat, DateValue};
use super::wiring::PasteSlot;

/// State for an editable [`DateField`](super::DateField): holds the validated [`DateValue`]
/// (`None` when empty or incomplete), partial segment drafts, the active segment / digit-entry
/// state machine, and the calendar popover phase.
#[derive(Clone, Debug)]
pub struct DateFieldState {
    pub(crate) id: u64,
    value: Option<DateValue>,
    slots: DateSlots,
    pub(crate) phase: SegmentEditPhase<DateSegment>,
    pub(crate) popover: DatePopoverPhase,
    pub(crate) paste: PasteSlot,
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
            phase: SegmentEditPhase::Idle,
            popover: DatePopoverPhase::Closed,
            paste: PasteSlot::default(),
            out_of_range: false,
        };
        s.set_value(value);
        s
    }

    /// Creates an empty state (`value() == None`).
    pub fn empty() -> DateFieldState {
        DateFieldState::new(None)
    }

    /// Unique per-instance identifier used to build default segment keys (`"date-{id}-..."`).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The last accepted valid [`DateValue`] (`None` when empty or incomplete).
    pub fn value(&self) -> Option<DateValue> {
        self.value
    }

    /// Current draft value stored in `segment`, or `None` if that segment is still empty
    /// (including while a leading `'0'` is buffered before a valid digit is applied).
    pub fn draft(&self, segment: DateSegment) -> Option<u32> {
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

    /// Whether any segment currently holds a draft value or an active in-progress digit buffer
    /// (such as a leading `'0'` typed into an empty month, day, or year segment).
    pub fn has_draft(&self) -> bool {
        self.slots.has_any() || matches!(self.phase, SegmentEditPhase::Typing { .. })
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
    pub fn phase(&self) -> SegmentEditPhase<DateSegment> {
        self.phase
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
            apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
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
            apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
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
        apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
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
        apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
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
        apply_no_effect(&mut self.phase, SegmentEditEvent::Settled(seg));
        let rounded = target.round().max(0.0) as u32;
        self.apply_segment_number(seg, rounded);
        if spec.constraints.is_bounded() && let Some(d) = self.assembled() {
            let clamped = spec.constraints.clamp(d);
            self.sync_slots_from(clamped);
        }
        let changed = self.sync_after_edit(spec);
        Some((changed, self.value))
    }

    pub(crate) fn apply_paste(
        &mut self,
        parsed: DateValue,
        spec: &DateSpec,
    ) -> Option<(Change<DateValue>, Option<DateValue>)> {
        let clamped = spec.constraints.clamp(parsed);
        if spec.constraints.is_disabled(clamped) {
            return None;
        }
        let previous = self.value;
        self.set_value(Some(clamped));
        Some((Change::between(previous, Some(clamped)), Some(clamped)))
    }

    pub(crate) fn format_segment(
        &self,
        seg: DateSegment,
        format: &DateFieldFormat,
        labels: Option<&DateLabels>,
    ) -> FormattedSegment {
        self.slots
            .format_segment(seg, self.phase.typing_for(seg), format, labels)
    }
}
