//! Read-only phase queries and cancellation of a [`TabDragState`].

use std::ops::Range;

use super::super::layout::SlotRef;
use super::super::auto_scroll::DropOntoSnapshot;
use super::super::group::PreparedGroups;
use super::drop_onto::{unit_partition_from_bounds, unit_partition_from_breaks, unpinned_units};
use super::{
    ActiveDrag, DropOntoDwell, DropState, Gesture, GroupDragActive, Lifted, PressTarget, TabDragMode, TabDragPhase,
    TabDragState, TabGroupDragMode, TabGroupDragPhase,
};

struct GroupInfo<'a> {
    id: &'a str,
    range: Range<usize>,
    tab_ids: &'a [String],
    slot_partition: (usize, usize),
    group_partition: (usize, usize),
}

impl TabDragState {
    /// Where a single-tab gesture stands.
    pub fn phase(&self) -> TabDragPhase {
        match &self.gesture {
            Gesture::Pressed { target: PressTarget::Tab { index, pinned, tab_pitch, .. }, .. } => {
                TabDragPhase::Pressed { index: *index, pinned: *pinned, tab_pitch: *tab_pitch }
            }
            Gesture::Dragging { active: ActiveDrag::Tab { mode, .. }, .. } => TabDragPhase::Dragging(*mode),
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
            Gesture::Dragging { active: ActiveDrag::Tab { mode: TabDragMode::Reorder { from, .. } | TabDragMode::TearOut { from, .. }, .. }, .. } => Some(*from),
            _ => None,
        }
    }
    /// The tab targeted for drop-onto during an active in-strip tab drag once hover dwell latches
    /// on its middle band, by its index.
    pub fn drop_onto_target(&self) -> Option<usize> {
        match &self.gesture {
            Gesture::Dragging {
                active: ActiveDrag::Tab { mode: TabDragMode::Reorder { .. }, .. },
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
                active: ActiveDrag::Tab { mode: TabDragMode::TearOut { .. }, .. } | ActiveDrag::Group(GroupDragActive::TearOut { .. }),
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
            active: ActiveDrag::Tab { mode: TabDragMode::TearOut { .. }, .. } | ActiveDrag::Group(GroupDragActive::TearOut { .. }),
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

    /// Reconciles an in-flight gesture against the live strip slots and normalized groups, resetting
    /// missing/hidden tab or missing group gestures to idle and remapping shifted indices.
    pub(in super::super) fn reconcile_slots(
        &mut self,
        slots: SlotRef<'_, '_>,
        prepared: &PreparedGroups,
        partitions: &[(usize, usize)],
        broken: &[bool],
        pinned_count: usize,
    ) -> bool {
        if matches!(self.gesture, Gesture::Idle { .. }) {
            return false;
        }
        let ids: Vec<&str> = (0..slots.len()).map(|i| slots.id(i)).collect();
        let pinned: Vec<bool> = (0..slots.len()).map(|i| slots.pinned(i)).collect();
        let groups: Vec<GroupInfo<'_>> = prepared
            .groups
            .iter()
            .enumerate()
            .map(|(gi, g)| GroupInfo {
                id: g.id.as_str(),
                range: g.range.clone(),
                tab_ids: prepared.tab_ids[gi].as_slice(),
                slot_partition: (0, 0),
                group_partition: (0, 0),
            })
            .collect();
        self.reconcile(&ids, &pinned, &prepared.hidden, partitions, &groups, Some(broken), pinned_count)
    }

    /// Reconciles an in-flight gesture against a published strip snapshot (idempotent).
    pub(in super::super) fn reconcile_snapshot(&mut self, snap: &DropOntoSnapshot) -> bool {
        if matches!(self.gesture, Gesture::Idle { .. }) {
            return false;
        }
        let ids: Vec<&str> = snap.ids.iter().map(String::as_str).collect();
        let groups: Vec<GroupInfo<'_>> = snap
            .groups
            .iter()
            .map(|g| GroupInfo {
                id: g.id.as_str(),
                range: g.range.clone(),
                tab_ids: g.tab_ids.as_slice(),
                slot_partition: g.slot_partition,
                group_partition: g.group_partition,
            })
            .collect();
        self.reconcile(&ids, &snap.pinned, &snap.hidden, &snap.partitions, &groups, None, snap.pinned_count)
    }

    fn reconcile(
        &mut self,
        ids: &[&str],
        pinned_flags: &[bool],
        hidden: &[bool],
        partitions: &[(usize, usize)],
        groups: &[GroupInfo<'_>],
        broken: Option<&[bool]>,
        pinned_count: usize,
    ) -> bool {
        let mut reset = false;
        let changed = match &mut self.gesture {
            Gesture::Idle { .. } => false,
            Gesture::Pressed { target: PressTarget::Tab { id, index, pinned, .. }, .. } => {
                match ids.iter().position(|tid| *tid == id.as_str()).filter(|&i| !hidden.get(i).copied().unwrap_or(false)) {
                    Some(live) => {
                        let live_pinned = pinned_flags.get(live).copied().unwrap_or(*pinned);
                        let moved = *index != live || *pinned != live_pinned;
                        *index = live;
                        *pinned = live_pinned;
                        moved
                    }
                    None => { reset = true; true }
                }
            }
            Gesture::Pressed { target: PressTarget::Group { id }, .. } => {
                if !groups.iter().any(|g| g.id == id.as_str()) { reset = true; true } else { false }
            }
            Gesture::Dragging { active: ActiveDrag::Tab { id, mode }, drop_onto, .. } => {
                match ids.iter().position(|tid| *tid == id.as_str()).filter(|&i| !hidden.get(i).copied().unwrap_or(false)) {
                    None => { reset = true; true }
                    Some(live) => {
                        let (lo, hi) = partitions.get(live).copied().unwrap_or((0, ids.len()));
                        let live_pinned = pinned_flags.get(live).copied().unwrap_or(false);
                        let mut dirty = false;
                        match mode {
                            TabDragMode::Reorder { from, to, pinned, .. } => {
                                let prev_from = *from;
                                let clamped_to = if hi > lo { (*to).clamp(lo, hi - 1) } else { live };
                                if *from != live || *to != clamped_to || *pinned != live_pinned {
                                    *from = live;
                                    *to = clamped_to;
                                    *pinned = live_pinned;
                                    dirty = true;
                                }
                                match drop_onto {
                                    DropOntoDwell::Latched { target, target_id } => {
                                        let valid = ids.iter().position(|tid| *tid == target_id.as_str()).filter(|&ti| {
                                            ti != live
                                                && !hidden.get(ti).copied().unwrap_or(true)
                                                && (lo..hi).contains(&ti)
                                                && pinned_flags.get(ti).copied() == Some(live_pinned)
                                        });
                                        if let Some(ti) = valid {
                                            if *target != ti { *target = ti; dirty = true; }
                                        } else {
                                            *drop_onto = DropOntoDwell::None;
                                            dirty = true;
                                        }
                                    }
                                    DropOntoDwell::Pending { target, .. } => {
                                        if prev_from != live
                                            || *target == live
                                            || *target >= ids.len()
                                            || hidden.get(*target).copied().unwrap_or(true)
                                            || !(lo..hi).contains(target)
                                            || pinned_flags.get(*target).copied() != Some(live_pinned)
                                        {
                                            *drop_onto = DropOntoDwell::None;
                                            dirty = true;
                                        }
                                    }
                                    DropOntoDwell::None => {}
                                }
                            }
                            TabDragMode::TearOut { from, .. } => {
                                if *from != live { *from = live; dirty = true; }
                            }
                        }
                        dirty
                    }
                }
            }
            Gesture::Dragging { active: ActiveDrag::Group(g), .. } => {
                let gid = match g {
                    GroupDragActive::Reorder { id, .. } | GroupDragActive::TearOut { id, .. } => id.as_str(),
                };
                match groups.iter().position(|info| info.id == gid) {
                    None => { reset = true; true }
                    Some(live_gi) => {
                        let group_ranges: Vec<Range<usize>> = groups.iter().map(|info| info.range.clone()).collect();
                        let (unit_ranges, unit_is_group, group_unit) = unpinned_units(ids.len(), pinned_count, &group_ranges);
                        let live_unit = group_unit[live_gi];
                        let live_range = unit_ranges[live_unit].clone();
                        let live_info = &groups[live_gi];
                        let live_tab_ids = live_info.tab_ids;
                        let (lo_unit, hi_unit) = match broken {
                            Some(b) => unit_partition_from_breaks(&unit_ranges, live_unit, b),
                            None => unit_partition_from_bounds(
                                &unit_ranges,
                                &unit_is_group,
                                live_unit,
                                live_gi,
                                live_info.slot_partition,
                                live_info.group_partition,
                            ),
                        };
                        let mut dirty = false;
                        let sync_ids = |tab_ids: &mut Vec<String>, dirty: &mut bool| {
                            if tab_ids.as_slice() != live_tab_ids {
                                *tab_ids = live_tab_ids.to_vec();
                                *dirty = true;
                            }
                        };
                        match g {
                            GroupDragActive::Reorder { from_unit, to_unit, from, to, from_group, to_group, tab_ids, .. } => {
                                let max_unit = hi_unit.saturating_sub(1).max(lo_unit);
                                let clamped_to = (*to_unit).clamp(lo_unit, max_unit);
                                let (new_to, new_to_group) = rune_headless::tab_strip::group_reorder_destination(
                                    live_unit, clamped_to, live_gi, &live_range, &unit_ranges, &unit_is_group,
                                );
                                if *from_unit != live_unit
                                    || *to_unit != clamped_to
                                    || *from != live_range
                                    || *from_group != live_gi
                                    || *to != new_to
                                    || *to_group != new_to_group
                                {
                                    *from_unit = live_unit;
                                    *to_unit = clamped_to;
                                    *from = live_range.clone();
                                    *from_group = live_gi;
                                    *to = new_to;
                                    *to_group = new_to_group;
                                    dirty = true;
                                }
                                sync_ids(tab_ids, &mut dirty);
                            }
                            GroupDragActive::TearOut { from_unit, from, tab_ids, .. } => {
                                if *from_unit != live_unit || *from != live_range {
                                    *from_unit = live_unit;
                                    *from = live_range.clone();
                                    dirty = true;
                                }
                                sync_ids(tab_ids, &mut dirty);
                            }
                        }
                        dirty
                    }
                }
            }
            Gesture::Dropping { drop, .. } => {
                let stale = match drop {
                    DropState::Tab { from, to } => *from >= ids.len() || *to >= ids.len(),
                    DropState::Group { id, .. } => !groups.iter().any(|g| g.id == id.as_str()),
                };
                if stale { reset = true; true } else { false }
            }
        };
        if reset {
            self.gesture = Gesture::default();
        }
        changed
    }
}
