//! Pointer motion and release transitions of a [`TabDragState`].

use std::time::Duration;

use super::super::auto_scroll::DropOntoSnapshot;
use super::super::group::GroupLane;
use super::{
    ActiveDrag, DropOntoDwell, DropState, Gesture, GroupDragActive, GroupReorderRelease, GroupTearOutRelease, Lane,
    Lifted, Release, TabDragMode, TabDragState, step_in_strip_dwell,
};

/// Result of advancing a single-tab drag in [`TabDragState::follow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) struct FollowStep {
    /// Whether the visible drag phase, offset, or latched drop-onto target changed.
    pub changed: bool,
    /// Remaining dwell time to schedule via `Tx::drag_repeat_after`, if hovering a drop-onto band.
    pub dwell_wait: Option<Duration>,
}

impl TabDragState {
    /// The pointer moved `along` and `across` the strip since a tab press (points), `offset` in
    /// both axes, with `in_cross_bounds` reporting whether the pointer lies inside the strip's
    /// cross-axis bounds, at runtime clock `now` (seconds).
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn follow(
        &mut self,
        lane: &Lane,
        source_id: &str,
        along: f32,
        across: f32,
        offset: [f32; 2],
        in_cross_bounds: bool,
        now: f64,
        snap: &DropOntoSnapshot,
    ) -> FollowStep {
        if !(along.is_finite() && across.is_finite() && offset[0].is_finite() && offset[1].is_finite()) {
            return FollowStep { changed: false, dwell_wait: None };
        }
        let torn = self.torn_out();
        let Some(grab) = self.grip() else { return FollowStep { changed: false, dwell_wait: None } };
        let dragging = torn || self.reordering();
        // dnd-kit's Distance constraint measures the travel either way, before reorder or tear-out.
        let dist = along.hypot(across);
        if !dragging && (dist < grab.slop || dist == 0.0) {
            return FollowStep { changed: false, dwell_wait: None };
        }
        let (lifted, prev_mode, prev_drop_onto) = match &self.gesture {
            Gesture::Dragging { active: ActiveDrag::Tab { mode, .. }, lifted, drop_onto, .. } => {
                let kept_lifted = if matches!(mode, TabDragMode::TearOut { .. }) { *lifted } else { Lifted::default() };
                (kept_lifted, Some(*mode), drop_onto.clone())
            }
            _ => (Lifted::default(), None, DropOntoDwell::None),
        };
        // A torn-out tab docks again only back over the strip: near it across, and along it
        // within a tab of its ends, not anywhere level with it.
        let pitch = lane.pitch.max(1.0);
        let over = lane.over(along);
        let detach = lane.tear.is_some_and(|t| if torn { across.abs() > t.reattach_distance || !over } else { across.abs() >= t.detach_distance });
        if detach {
            self.gesture = Gesture::Dragging {
                active: ActiveDrag::Tab { id: source_id.to_owned(), mode: TabDragMode::TearOut { from: lane.index, offset } },
                grab,
                lifted,
                drop_onto: DropOntoDwell::None,
            };
            return FollowStep { changed: true, dwell_wait: None };
        }
        let candidate = if in_cross_bounds {
            lane.resolve_drop_onto(&snap.allow, grab.grab_along, along)
                .and_then(|idx| snap.ids.get(idx).filter(|tid| tid.as_str() != source_id).cloned().map(|tid| (idx, tid)))
        } else {
            None
        };
        let (drop_onto, dwell_wait) = step_in_strip_dwell(&prev_drop_onto, candidate, lane.drop_onto_dwell, now);
        let (to, delta) = lane.resolve(along);
        let mode = TabDragMode::Reorder { from: lane.index, to, delta, pitch, pinned: lane.pinned };
        let changed = !dragging || prev_mode != Some(mode) || prev_drop_onto.latched() != drop_onto.latched();
        self.gesture = Gesture::Dragging { active: ActiveDrag::Tab { id: source_id.to_owned(), mode }, grab, lifted: Lifted::default(), drop_onto };
        FollowStep { changed, dwell_wait }
    }

    /// The pointer moved `along` and `across` the strip since a group-header press (points),
    /// `offset` in both axes. Returns whether the phase changed or the lifted group moved.
    pub(in super::super) fn follow_group(&mut self, lane: &GroupLane, along: f32, across: f32, offset: [f32; 2]) -> bool {
        if !(along.is_finite() && across.is_finite() && offset[0].is_finite() && offset[1].is_finite()) {
            return false;
        }
        let torn = self.torn_out();
        let Some(grab) = self.grip() else { return false };
        let dragging = torn || self.reordering();
        let dist = along.hypot(across);
        if !dragging && (dist < grab.slop || dist == 0.0) {
            return false;
        }
        let lifted = match &self.gesture {
            Gesture::Dragging { active: ActiveDrag::Group(GroupDragActive::TearOut { .. }), lifted, .. } => *lifted,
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
                drop_onto: DropOntoDwell::None,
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
            drop_onto: DropOntoDwell::None,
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
            Gesture::Dragging {
                active: ActiveDrag::Tab { mode: TabDragMode::Reorder { .. }, .. },
                grab,
                drop_onto: DropOntoDwell::Latched { target_id, .. },
                ..
            } if !cancelled => (
                Gesture::Idle { swallow_click: on_target && !grab.past_slop },
                Release::DropOnto(target_id.into_boxed_str()),
            ),
            Gesture::Dragging { active: ActiveDrag::Tab { mode: TabDragMode::Reorder { from, to, .. }, .. }, grab, .. } if !cancelled && from != to => {
                (Gesture::Dropping { drop: DropState::Tab { from, to }, swallow_click: on_target && !grab.past_slop }, Release::Reorder { to })
            }
            Gesture::Dragging { active: ActiveDrag::Tab { mode: TabDragMode::TearOut { offset, .. }, .. }, grab, .. } if !cancelled => {
                (Gesture::Idle { swallow_click: on_target && !grab.past_slop }, Release::TearOut { offset })
            }
            Gesture::Dragging {
                active: ActiveDrag::Group(GroupDragActive::Reorder { id, from_unit, to_unit, from, to, to_group, tab_ids, .. }),
                grab,
                ..
            } if !cancelled && from_unit != to_unit => (
                Gesture::Dropping {
                    drop: DropState::Group { id: id.clone(), from, to },
                    swallow_click: on_target && !grab.past_slop,
                },
                Release::GroupReorder(Box::new(GroupReorderRelease {
                    id,
                    to,
                    to_group,
                    tab_ids: tab_ids.into_boxed_slice(),
                })),
            ),
            Gesture::Dragging {
                active: ActiveDrag::Group(GroupDragActive::TearOut { id, tab_ids, offset, .. }),
                grab,
                ..
            } if !cancelled => (
                Gesture::Idle { swallow_click: on_target && !grab.past_slop },
                Release::GroupTearOut(Box::new(GroupTearOutRelease {
                    id,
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
