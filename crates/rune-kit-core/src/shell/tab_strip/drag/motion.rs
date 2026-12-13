//! Pointer motion and release transitions of a [`TabDragState`].

use super::super::group::GroupLane;
use super::{
    ActiveDrag, DropState, Gesture, GroupDragActive, GroupReorderRelease, GroupTearOutRelease, Lane, Lifted, Release,
    TabDragMode, TabDragState,
};

impl TabDragState {
    /// The pointer moved `along` and `across` the strip since a tab press (points), `offset` in
    /// both axes. Returns whether the phase changed or the lifted tab moved.
    pub(in super::super) fn follow(&mut self, lane: &Lane, along: f32, across: f32, offset: [f32; 2]) -> bool {
        let torn = self.torn_out();
        let Some(grab) = self.grip() else { return false };
        let dragging = torn || self.reordering();
        // dnd-kit's Distance constraint measures the travel either way, before reorder or tear-out.
        let dist = along.hypot(across);
        if !dragging && (dist < grab.slop || dist == 0.0) {
            return false;
        }
        let lifted = match self.gesture {
            Gesture::Dragging { active: ActiveDrag::Tab(TabDragMode::TearOut { .. }), lifted, .. } => lifted,
            _ => Lifted::default(),
        };
        // A torn-out tab docks again only back over the strip: near it across, and along it
        // within a tab of its ends, not anywhere level with it.
        let pitch = lane.pitch.max(1.0);
        let over = lane.over(along);
        let detach = lane.tear.is_some_and(|t| if torn { across.abs() > t.reattach_distance || !over } else { across.abs() >= t.detach_distance });
        if detach {
            self.gesture = Gesture::Dragging { active: ActiveDrag::Tab(TabDragMode::TearOut { from: lane.index, offset }), grab, lifted };
            return true;
        }
        let (to, delta) = lane.resolve(along);
        let mode = TabDragMode::Reorder { from: lane.index, to, delta, pitch, pinned: lane.pinned };
        self.gesture = Gesture::Dragging { active: ActiveDrag::Tab(mode), grab, lifted: Lifted::default() };
        true
    }

    /// The pointer moved `along` and `across` the strip since a group-header press (points),
    /// `offset` in both axes. Returns whether the phase changed or the lifted group moved.
    pub(in super::super) fn follow_group(&mut self, lane: &GroupLane, along: f32, across: f32, offset: [f32; 2]) -> bool {
        let torn = self.torn_out();
        let Some(grab) = self.grip() else { return false };
        let dragging = torn || self.reordering();
        let dist = along.hypot(across);
        if !dragging && (dist < grab.slop || dist == 0.0) {
            return false;
        }
        let lifted = match self.gesture {
            Gesture::Dragging { active: ActiveDrag::Group(GroupDragActive::TearOut { .. }), lifted, .. } => lifted,
            _ => Lifted::default(),
        };
        let over = lane.over(along);
        let detach = lane.tear.is_some_and(|t| if torn { across.abs() > t.reattach_distance || !over } else { across.abs() >= t.detach_distance });
        if detach {
            self.gesture = Gesture::Dragging {
                active: ActiveDrag::Group(GroupDragActive::TearOut {
                    id: lane.id.clone(),
                    from_unit: lane.unit_index,
                    from: lane.range.clone(),
                    tab_ids: lane.tab_ids.clone(),
                    drag_span: lane.drag_span,
                    offset,
                }),
                grab,
                lifted,
            };
            return true;
        }
        let (to_unit, delta, to, to_group) = lane.resolve(along);
        self.gesture = Gesture::Dragging {
            active: ActiveDrag::Group(GroupDragActive::Reorder {
                id: lane.id.clone(),
                from_unit: lane.unit_index,
                to_unit,
                from: lane.range.clone(),
                to,
                from_group: lane.group_index,
                to_group,
                tab_ids: lane.tab_ids.clone(),
                drag_span: lane.drag_span,
                delta,
            }),
            grab,
            lifted: Lifted::default(),
        };
        true
    }

    /// The button came up, `cancelled` by Escape or a lost window, `on_target` with the pointer
    /// still over the pressed tab or group header (a click follows the release then).
    /// `swallow` decides, for a press that never became a drag, whether its click does nothing
    /// (the press already selected the tab).
    pub(in super::super) fn release(&mut self, cancelled: bool, on_target: bool, swallow: bool) -> Release {
        let (gesture, release) = match std::mem::take(&mut self.gesture) {
            Gesture::Pressed { grab, .. } => (Gesture::Idle { swallow_click: !cancelled && !grab.past_slop && swallow }, Release::Click),
            Gesture::Dragging { active: ActiveDrag::Tab(TabDragMode::Reorder { from, to, .. }), grab, .. } if !cancelled && from != to => {
                (Gesture::Dropping { drop: DropState::Tab { from, to }, swallow_click: on_target && !grab.past_slop }, Release::Reorder { from, to })
            }
            Gesture::Dragging { active: ActiveDrag::Tab(TabDragMode::TearOut { from, offset }), grab, .. } if !cancelled => {
                (Gesture::Idle { swallow_click: on_target && !grab.past_slop }, Release::TearOut { from, offset })
            }
            Gesture::Dragging {
                active: ActiveDrag::Group(GroupDragActive::Reorder { id, from_unit, to_unit, from, to, from_group, to_group, tab_ids, .. }),
                grab,
                ..
            } if !cancelled && from_unit != to_unit => (
                Gesture::Dropping {
                    drop: DropState::Group { id: id.clone(), from: from.clone(), to },
                    swallow_click: on_target && !grab.past_slop,
                },
                Release::GroupReorder(Box::new(GroupReorderRelease {
                    id,
                    from,
                    to,
                    from_group,
                    to_group,
                    tab_ids: tab_ids.into_boxed_slice(),
                })),
            ),
            Gesture::Dragging {
                active: ActiveDrag::Group(GroupDragActive::TearOut { id, from, tab_ids, offset, .. }),
                grab,
                ..
            } if !cancelled => (
                Gesture::Idle { swallow_click: on_target && !grab.past_slop },
                Release::GroupTearOut(Box::new(GroupTearOutRelease {
                    id,
                    range: from,
                    tab_ids: tab_ids.into_boxed_slice(),
                    offset,
                })),
            ),
            Gesture::Dragging { grab, .. } => (Gesture::Idle { swallow_click: !cancelled && on_target && !grab.past_slop }, Release::None),
            other => (other, Release::None),
        };
        self.gesture = gesture;
        release
    }
}
