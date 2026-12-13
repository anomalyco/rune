//! Read-only phase queries and cancellation of a [`TabDragState`].

use super::{
    ActiveDrag, DropOntoDwell, DropState, Gesture, GroupDragActive, Lifted, PressTarget, TabDragMode, TabDragPhase,
    TabDragState, TabGroupDragMode, TabGroupDragPhase,
};

impl TabDragState {
    /// Where a single-tab gesture stands.
    pub fn phase(&self) -> TabDragPhase {
        match &self.gesture {
            Gesture::Pressed { target: PressTarget::Tab { index, pinned, tab_pitch }, .. } => {
                TabDragPhase::Pressed { index: *index, pinned: *pinned, tab_pitch: *tab_pitch }
            }
            Gesture::Dragging { active: ActiveDrag::Tab(mode), .. } => TabDragPhase::Dragging(*mode),
            Gesture::Dropping { drop: DropState::Tab { from, to }, .. } => TabDragPhase::Dropping { from: *from, to: *to },
            _ => TabDragPhase::Idle,
        }
    }
    /// Where a tab-group gesture stands.
    pub fn group_phase(&self) -> TabGroupDragPhase {
        match &self.gesture {
            Gesture::Pressed { target: PressTarget::Group { id }, .. } => TabGroupDragPhase::Pressed { id: id.clone() },
            Gesture::Dragging { active: ActiveDrag::Group(g), .. } => match g {
                GroupDragActive::Reorder { id, from, to, delta, .. } => TabGroupDragPhase::Dragging(TabGroupDragMode::Reorder {
                    id: id.clone(),
                    from: from.clone(),
                    to: *to,
                    delta: *delta,
                }),
                GroupDragActive::TearOut { id, from, offset, .. } => TabGroupDragPhase::Dragging(TabGroupDragMode::TearOut {
                    id: id.clone(),
                    from: from.clone(),
                    offset: *offset,
                }),
            },
            Gesture::Dropping { drop: DropState::Group { id, from, to }, .. } => {
                TabGroupDragPhase::Dropping { id: id.clone(), from: from.clone(), to: *to }
            }
            _ => TabGroupDragPhase::Idle,
        }
    }
    /// The tab lifted by a single-tab drag (reordering or torn out), by its index.
    pub fn dragging(&self) -> Option<usize> {
        match &self.gesture {
            Gesture::Dragging { active: ActiveDrag::Tab(TabDragMode::Reorder { from, .. } | TabDragMode::TearOut { from, .. }), .. } => Some(*from),
            _ => None,
        }
    }
    /// The tab targeted for drop-onto during an active in-strip tab drag once hover dwell latches
    /// on its middle band, by its index.
    pub fn drop_onto_target(&self) -> Option<usize> {
        match &self.gesture {
            Gesture::Dragging {
                active: ActiveDrag::Tab(TabDragMode::Reorder { .. }),
                drop_onto: DropOntoDwell::Latched { target, .. },
                ..
            } => Some(*target),
            _ => None,
        }
    }
    /// The group lifted by a group drag (reordering or torn out), by its id.
    pub fn dragging_group(&self) -> Option<&str> {
        match &self.gesture {
            Gesture::Dragging {
                active: ActiveDrag::Group(GroupDragActive::Reorder { id, .. } | GroupDragActive::TearOut { id, .. }),
                ..
            } => Some(id.as_str()),
            _ => None,
        }
    }
    /// Whether a tab or group is torn out of the strip.
    pub fn torn_out(&self) -> bool {
        matches!(
            self.gesture,
            Gesture::Dragging {
                active: ActiveDrag::Tab(TabDragMode::TearOut { .. }) | ActiveDrag::Group(GroupDragActive::TearOut { .. }),
                ..
            }
        )
    }
    /// The id of the group currently torn out of the strip, if any.
    pub fn torn_out_group(&self) -> Option<&str> {
        match &self.gesture {
            Gesture::Dragging { active: ActiveDrag::Group(GroupDragActive::TearOut { id, .. }), .. } => Some(id.as_str()),
            _ => None,
        }
    }
    /// The tab under the pointer, by id.
    pub fn hovered(&self) -> Option<&str> {
        self.hovered.as_deref()
    }
    /// Drops a gesture in flight (a layout switch, a rename starting): the tab or group springs back.
    pub fn cancel(&mut self) {
        if !matches!(self.gesture, Gesture::Idle { .. }) { self.gesture = Gesture::default(); }
    }
    /// The torn-out tab or group now shows in a window of its own that follows the pointer
    /// (`on_tear_move` / `on_group_tear_move`): the strip stops drawing it until the gesture ends,
    /// or until it docks back into the strip.
    pub fn hand_off(&mut self) {
        if let Gesture::Dragging {
            active: ActiveDrag::Tab(TabDragMode::TearOut { .. }) | ActiveDrag::Group(GroupDragActive::TearOut { .. }),
            lifted,
            ..
        } = &mut self.gesture
        {
            lifted.handed_off = true;
        }
    }
    /// Whether the torn-out tab or group shows in a window of its own ([`Self::hand_off`]).
    pub fn handed_off(&self) -> bool {
        matches!(self.gesture, Gesture::Dragging { lifted: Lifted { handed_off: true, .. }, .. })
    }
}
