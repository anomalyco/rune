//! How far each tab, group header, and break sits from its place during a [`TabDragState`] gesture.

use super::{ActiveDrag, Gesture, GroupDragActive, TabDragMode, TabDragState};

impl TabDragState {
    fn shift_axis(&self, vertical: bool, along: f32) -> [f32; 2] {
        if vertical {
            [0.0, along]
        } else if self.is_rtl_x() {
            [-along, 0.0]
        } else {
            [along, 0.0]
        }
    }

    /// How far a break before tab `before` sits from its place, `[x, y]`: with the tabs after a
    /// torn-out tab or group, which close the gap it left. A reorder moves no break, as it stays
    /// between two of them.
    pub(in super::super) fn break_shift(&self, before: usize, vertical: bool) -> [f32; 2] {
        match &self.gesture {
            Gesture::Dragging { active: ActiveDrag::Tab { mode: TabDragMode::TearOut { from, .. }, .. }, grab, .. } if before > *from => {
                self.shift_axis(vertical, -grab.pitch)
            }
            Gesture::Dragging { active: ActiveDrag::Group(GroupDragActive::TearOut { from, drag_span, .. }), .. }
                if before >= from.end && (before > from.start || !from.is_empty()) =>
            {
                self.shift_axis(vertical, -*drag_span)
            }
            _ => [0.0; 2],
        }
    }

    /// How far unpinned unit `unit_index` sits from its place during a group drag, `[x, y]`.
    pub(in super::super) fn unit_shift(&self, unit_index: usize, vertical: bool) -> [f32; 2] {
        match &self.gesture {
            Gesture::Dragging { active: ActiveDrag::Group(GroupDragActive::Reorder { from_unit, to_unit, drag_span, delta, .. }), .. } => {
                let along = if unit_index == *from_unit {
                    *delta
                } else if *from_unit < unit_index && unit_index <= *to_unit {
                    -*drag_span
                } else if *to_unit <= unit_index && unit_index < *from_unit {
                    *drag_span
                } else {
                    0.0
                };
                self.shift_axis(vertical, along)
            }
            Gesture::Dragging { active: ActiveDrag::Group(GroupDragActive::TearOut { from_unit, drag_span, offset, .. }), .. } => {
                if unit_index == *from_unit {
                    *offset
                } else if unit_index > *from_unit {
                    self.shift_axis(vertical, -*drag_span)
                } else {
                    [0.0; 2]
                }
            }
            _ => [0.0; 2],
        }
    }

    /// How far a group header at `group_unit` (starting at `group_start`) sits from its place.
    pub(in super::super) fn header_shift(&self, group_unit: usize, group_start: usize, vertical: bool) -> [f32; 2] {
        match &self.gesture {
            Gesture::Dragging { active: ActiveDrag::Group(_), .. } => self.unit_shift(group_unit, vertical),
            Gesture::Dragging { active: ActiveDrag::Tab { mode: TabDragMode::TearOut { from, .. }, .. }, grab, .. } if group_start > *from => {
                self.shift_axis(vertical, -grab.pitch)
            }
            _ => [0.0; 2],
        }
    }

    /// How far tab `index` (in optional unpinned unit `unit`) sits from its place, `[x, y]`.
    pub(in super::super) fn tab_shift(&self, index: usize, unit: Option<usize>, vertical: bool) -> [f32; 2] {
        if matches!(self.gesture, Gesture::Dragging { active: ActiveDrag::Group(_), .. }) {
            return unit.map_or([0.0; 2], |u| self.unit_shift(u, vertical));
        }
        match &self.gesture {
            Gesture::Dragging { active: ActiveDrag::Tab { mode: TabDragMode::Reorder { from, to, delta, pitch, .. }, .. }, drop_onto, .. } => {
                let along = if index == *from {
                    *delta
                } else if drop_onto.latched().is_some() {
                    0.0
                } else if *from < index && index <= *to {
                    -*pitch
                } else if *to <= index && index < *from {
                    *pitch
                } else {
                    0.0
                };
                self.shift_axis(vertical, along)
            }
            Gesture::Dragging { active: ActiveDrag::Tab { mode: TabDragMode::TearOut { from, offset }, .. }, grab, .. } => match index {
                i if i == *from => *offset,
                i if i > *from => self.shift_axis(vertical, -grab.pitch),
                _ => [0.0; 2],
            },
            _ => [0.0; 2],
        }
    }
}
