//! A tab strip's pointer gestures as one explicit state machine, kept in the app's state:
//! `Idle → Pressed → Dragging(Reorder | TearOut) → Dropping → Idle` for both single tabs and tab
//! groups. Beside it, a tab dragged in from another strip (another window's) opens a gap where it
//! would land. Each phase carries only what's true in it (where the press landed, the torn-out
//! rect, a click to swallow after a drag), as Desktop's `pane-drag-machine.ts` does for its
//! panes' tabs.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use super::group::GroupLane;

/// Points the pointer travels before a press becomes a reorder (a finger's 8 points are the
/// runtime's touch slop, which holds its moves back until then, as dnd-kit's touch constraint).
const SLOP: f32 = 4.0;

/// The gestures of one [`TabStrip`](super::TabStrip), owned by the app (`TabDragState::default()`)
/// and passed to [`TabStrip::drag_state`](super::TabStrip::drag_state). One instance can serve a
/// strip that moves between layouts; [`TabDragState::cancel`] drops a gesture in flight.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TabDragState {
    gesture: Gesture,
    /// Holds a horizontal strip's tab width while the pointer closes tabs one after another, so
    /// the next close button lands under the pointer. Set when a tab closes from the pointer;
    /// cleared when the pointer leaves the strip, and the tabs then spring to their new width.
    pub width_lock: Option<f32>,
    hovered: Option<String>,
    /// A tab dragged from another strip hovers here ([`Self::set_incoming`]).
    incoming: Incoming,
}

/// A tab dragged in from another strip (another window's), as one mode: no tab, or one hovering
/// at a point in this window's points with the slot the strip opened its gap at.
#[derive(Clone, Debug, Default, PartialEq)]
enum Incoming {
    #[default]
    None,
    Landing {
        point: [f32; 2],
        /// The slot the strip opens its gap at for the incoming tab, as it last built; shared
        /// with the copy the strip builds from, which finds it.
        slot: Rc<Cell<Option<usize>>>,
        /// In the copy the strip builds from: the incoming tab's slot and the gap's length.
        gap: Option<(usize, f32)>,
    },
}

impl Incoming {
    fn landing(point: [f32; 2]) -> Self {
        Incoming::Landing { point, slot: Rc::new(Cell::new(None)), gap: None }
    }
    /// Where the tab hovers, only while no gesture of the strip's own is running.
    fn point(&self) -> Option<[f32; 2]> {
        match self {
            Incoming::Landing { point, .. } => Some(*point),
            Incoming::None => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum TabDragPhase {
    #[default]
    Idle,
    /// The primary button went down on tab `index` and hasn't travelled past the slop yet.
    Pressed { index: usize, pinned: bool, tab_pitch: f32 },
    Dragging(TabDragMode),
    /// A reorder drop, while the strip's `on_reorder` moves the tab. Back to `Idle` right after.
    Dropping { from: usize, to: usize },
}

/// Where a tab-group drag gesture stands ([`TabDragState::group_phase`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum TabGroupDragPhase {
    #[default]
    Idle,
    /// The primary button went down on group `id`'s header and hasn't travelled past the slop yet.
    Pressed { id: String },
    Dragging(TabGroupDragMode),
    /// A group reorder drop, while `on_group_reorder` moves the group. Back to `Idle` right after.
    Dropping { id: String, from: Range<usize>, to: usize },
}

/// Active mode of a tab-group drag gesture.
#[derive(Clone, Debug, PartialEq)]
pub enum TabGroupDragMode {
    /// Along the strip: the group (header + member tabs) follows the pointer and passed units
    /// (ungrouped tabs and other groups) step aside without splitting any group.
    Reorder {
        id: String,
        from: Range<usize>,
        to: usize,
        /// The clamped pointer travel along the strip, in points.
        delta: f32,
    },
    /// Pulled off the strip: the group follows the pointer freely and neighbours close the gap.
    TearOut {
        id: String,
        from: Range<usize>,
        /// Pointer travel `[dx, dy]` in points, unclamped.
        offset: [f32; 2],
    },
}

/// The gesture as the strip keeps it: one explicit state machine covering single-tab and group
/// drags, carrying only what is valid in each phase.
#[derive(Clone, Debug, PartialEq)]
enum Gesture {
    /// `swallow_click`: a drag was released over its own tab, whose click that follows does nothing.
    Idle { swallow_click: bool },
    Pressed { target: PressTarget, grab: Grab },
    Dragging { active: ActiveDrag, grab: Grab, lifted: Lifted },
    Dropping { drop: DropState, swallow_click: bool },
}

impl Default for Gesture {
    fn default() -> Self { Self::Idle { swallow_click: false } }
}

#[derive(Clone, Debug, PartialEq)]
enum PressTarget {
    Tab { index: usize, pinned: bool, tab_pitch: f32 },
    Group { id: String },
}

#[derive(Clone, Debug, PartialEq)]
enum ActiveDrag {
    Tab(TabDragMode),
    Group(GroupDragActive),
}

#[derive(Clone, Debug, PartialEq)]
enum GroupDragActive {
    Reorder {
        id: String,
        from_unit: usize,
        to_unit: usize,
        from: Range<usize>,
        to: usize,
        from_group: usize,
        to_group: usize,
        tab_ids: Vec<String>,
        drag_span: f32,
        delta: f32,
    },
    TearOut {
        id: String,
        from_unit: usize,
        from: Range<usize>,
        tab_ids: Vec<String>,
        drag_span: f32,
        offset: [f32; 2],
    },
}

#[derive(Clone, Debug, PartialEq)]
enum DropState {
    Tab { from: usize, to: usize },
    Group { id: String, from: Range<usize>, to: usize },
}

/// Where a press landed: in the tab or group header, in its own points; how far the strip had
/// scrolled along itself then, so a drag that scrolls it keeps the dragged item under the pointer;
/// and its pitch/span, for the gap its neighbours close while it's torn out.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Grab {
    at: [f32; 2],
    scrolled: f32,
    pitch: f32,
    /// Crossed the runtime's click slop on either axis, so no `on_press` follows the release.
    past_slop: bool,
}

/// A torn-out tab or group: its layout rect in window points once reported, and whether it shows
/// in a window of its own ([`TabDragState::hand_off`]). A reorder keeps neither.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Lifted {
    rect: Option<[f32; 4]>,
    handed_off: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TabDragMode {
    /// Along the strip: the tab follows the pointer, held inside its partition (pinned or not),
    /// and the tabs it passes step aside.
    Reorder {
        from: usize,
        to: usize,
        /// The clamped pointer travel along the strip, in points.
        delta: f32,
        pitch: f32,
        pinned: bool,
    },
    /// Pulled off the strip: the tab follows the pointer freely and its neighbours close the gap.
    TearOut {
        from: usize,
        /// Pointer travel `[dx, dy]` in points, unclamped.
        offset: [f32; 2],
    },
}

/// A strip's tear-out gesture: dragging a tab or group this far across the strip detaches it, and
/// bringing it back within `reattach_distance` docks it again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TearOutSpec {
    /// Points across the strip before a drag detaches (36 for a horizontal strip, 48 vertical).
    pub detach_distance: f32,
    /// Points across the strip within which a torn-out tab or group rejoins the reorder (24).
    pub reattach_distance: f32,
    /// Whether the strip's only tab (or only group) tears out too (false). Set it when a window's
    /// last tab or group can go to another window's strip, as a browser's can, and the window it
    /// leaves then closes.
    pub lone: bool,
}

impl Default for TearOutSpec {
    fn default() -> Self {
        Self { detach_distance: 36.0, reattach_distance: 24.0, lone: false }
    }
}

/// One tab's place in the gesture: its index, the range it reorders in, its own pitch, and the
/// strip's per-tab pitches for variable-width reordering.
#[derive(Clone, Debug)]
pub(super) struct Lane {
    pub index: usize,
    /// The partition it stays in: `lo..hi`.
    pub lo: usize,
    pub hi: usize,
    pub pitch: f32,
    pub pitches: Rc<[f32]>,
    pub pinned: bool,
    pub tear: Option<TearOutSpec>,
}

impl Lane {
    fn min_delta(&self) -> f32 {
        let end = self.index.min(self.pitches.len());
        let start = self.lo.min(end);
        -self.pitches[start..end].iter().sum::<f32>()
    }

    fn max_delta(&self) -> f32 {
        let end = self.hi.min(self.pitches.len());
        let start = (self.index + 1).min(end);
        self.pitches[start..end].iter().sum::<f32>()
    }

    /// Whether `along` is still over this partition (within one tab pitch of either end).
    fn over(&self, along: f32) -> bool {
        let margin = self.pitch.max(1.0);
        (self.min_delta() - margin..=self.max_delta() + margin).contains(&along)
    }

    /// Resolves pointer travel `along` into `(to, clamped_delta)` using each neighbour's own
    /// midpoint, matching [`GroupLane::resolve`] for variable-width tabs.
    fn resolve(&self, along: f32) -> (usize, f32) {
        let delta = along.clamp(self.min_delta().min(0.0), self.max_delta().max(0.0));
        let mut to = self.index;
        let len = self.pitches.len();
        if delta > 0.0 {
            let end = self.hi.min(len);
            let mut acc = 0.0;
            for j in (self.index + 1).min(end)..end {
                let span = self.pitches[j];
                if span == 0.0 { continue; }
                if delta >= acc + span * 0.5 { acc += span; to = j; } else { break; }
            }
        } else if delta < 0.0 {
            let end = self.index.min(len);
            let mut acc = 0.0;
            for j in (self.lo.min(end)..end).rev() {
                let span = self.pitches[j];
                if span == 0.0 { continue; }
                if delta <= -(acc + span * 0.5) { acc += span; to = j; } else { break; }
            }
        }
        (to, delta)
    }
}

/// What a release did.
pub(super) enum Release {
    None,
    /// A press that never became a drag.
    Click,
    Reorder { from: usize, to: usize },
    TearOut { from: usize, offset: [f32; 2] },
    GroupReorder {
        id: String,
        from: Range<usize>,
        to: usize,
        from_group: usize,
        to_group: usize,
        tab_ids: Vec<String>,
    },
    GroupTearOut {
        id: String,
        range: Range<usize>,
        tab_ids: Vec<String>,
        offset: [f32; 2],
    },
}

impl TabDragState {
    pub fn new() -> Self {
        Self::default()
    }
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
        match self.gesture {
            Gesture::Dragging { active: ActiveDrag::Tab(TabDragMode::Reorder { from, .. } | TabDragMode::TearOut { from, .. }), .. } => Some(from),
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
    /// The click that follows a drag released over its own tab or header: true once, and the click does nothing.
    pub(super) fn take_swallowed_click(&mut self) -> bool {
        match &mut self.gesture {
            Gesture::Idle { swallow_click } => std::mem::take(swallow_click),
            _ => false,
        }
    }
    /// The strip's `on_reorder` or `on_group_reorder` moved the dropped item: the gesture is over.
    pub(super) fn dropped(&mut self) {
        if let Gesture::Dropping { swallow_click, .. } = self.gesture { self.gesture = Gesture::Idle { swallow_click }; }
    }
    /// A tab dragged from another strip (another window's) is over this one at `point`, in this
    /// window's points, or has left it (`None`): the tabs past the slot it would land in step
    /// aside on the strip's reorder spring, as they do for a tab dragged within the strip, and
    /// close again when it leaves.
    pub fn set_incoming(&mut self, point: Option<[f32; 2]>) {
        match (point, &mut self.incoming) {
            (Some(point), Incoming::Landing { point: at, .. }) => *at = point,
            (Some(point), Incoming::None) => self.incoming = Incoming::landing(point),
            (None, incoming) => {
                if let Incoming::Landing { slot, .. } = incoming {
                    slot.set(None);
                }
                *incoming = Incoming::None;
            }
        }
    }
    /// Where the incoming tab lands if it's let go now: the slot the strip opened its gap at, from
    /// the tabs' own lengths and the strip's scroll, as the strip last built. `None` before the
    /// strip built with it, or once it left.
    pub fn incoming_slot(&self) -> Option<usize> {
        match &self.incoming {
            Incoming::Landing { slot, .. } => slot.get(),
            Incoming::None => None,
        }
    }
    pub(super) fn incoming(&self) -> Option<[f32; 2]> {
        self.incoming.point().filter(|_| matches!(self.gesture, Gesture::Idle { .. }))
    }
    /// Whether the strip opened a gap for an incoming tab: its tabs step aside on the reorder spring.
    pub(super) fn gap_open(&self) -> bool {
        matches!(self.incoming, Incoming::Landing { gap: Some(_), .. })
    }
    /// The incoming tab's slot and length, in the copy the strip builds from.
    pub(super) fn gap(&self) -> Option<(usize, f32)> {
        match &self.incoming {
            Incoming::Landing { gap, .. } => *gap,
            Incoming::None => None,
        }
    }
    /// In the copy the strip builds from: the incoming tab lands at `slot`, `pitch` long.
    pub(super) fn open_gap(&mut self, slot_at: usize, pitch: f32) {
        if let Incoming::Landing { slot, gap, .. } = &mut self.incoming {
            slot.set(Some(slot_at));
            *gap = Some((slot_at, pitch));
        }
    }

    pub(super) fn set_hovered(&mut self, id: &str, inside: bool) {
        if inside {
            self.hovered = Some(id.to_owned());
        } else if self.hovered.as_deref() == Some(id) {
            self.hovered = None;
        }
    }
    /// The pointer left the strip: whether that let go of a width lock, which moves the tabs.
    pub(super) fn leave(&mut self) -> bool {
        self.hovered = None;
        self.width_lock.take().is_some()
    }
    pub(super) fn report_rect(&mut self, rect: [f32; 4]) {
        if let Gesture::Dragging {
            active: ActiveDrag::Tab(TabDragMode::TearOut { .. }) | ActiveDrag::Group(GroupDragActive::TearOut { .. }),
            lifted,
            ..
        } = &mut self.gesture
        {
            lifted.rect = Some(rect);
        }
    }
    /// The lifted tab or group header's layout rect `[x, y, w, h]` in window points, once reported.
    pub(super) fn lifted_rect(&self) -> Option<[f32; 4]> {
        match self.gesture {
            Gesture::Dragging { lifted, .. } => lifted.rect,
            _ => None,
        }
    }

    fn grip(&self) -> Option<Grab> {
        match self.gesture {
            Gesture::Pressed { grab, .. } | Gesture::Dragging { grab, .. } => Some(grab),
            _ => None,
        }
    }

    /// Where the press landed in the tab or group header, in its own points.
    pub(super) fn grab(&self) -> [f32; 2] {
        self.grip().map_or([0.0; 2], |g| g.at)
    }

    /// The press landed at `grab` in a tab, with the strip scrolled `scrolled` along itself.
    pub(super) fn press(&mut self, lane: &Lane, grab: [f32; 2], scrolled: f32) {
        let grab = Grab { at: grab, scrolled, pitch: lane.pitch, past_slop: false };
        self.gesture = Gesture::Pressed {
            target: PressTarget::Tab { index: lane.index, pinned: lane.pinned, tab_pitch: lane.pitch },
            grab,
        };
    }

    /// The press landed at `grab` in a group header, with the strip scrolled `scrolled` along itself.
    pub(super) fn press_group(&mut self, lane: &GroupLane, grab: [f32; 2], scrolled: f32) {
        let grab = Grab { at: grab, scrolled, pitch: lane.drag_span, past_slop: false };
        self.gesture = Gesture::Pressed { target: PressTarget::Group { id: lane.id.clone() }, grab };
    }

    /// Records pointer travel `offset` since the press, to know whether the runtime will suppress
    /// the release's `on_press`.
    pub(super) fn note_travel(&mut self, offset: [f32; 2]) {
        if offset[0].abs() <= SLOP && offset[1].abs() <= SLOP {
            return;
        }
        match &mut self.gesture {
            Gesture::Pressed { grab, .. } | Gesture::Dragging { grab, .. } => grab.past_slop = true,
            _ => {}
        }
    }

    /// How much further the strip has scrolled since the press, at `scrolled` now.
    pub(super) fn scrolled_since(&self, scrolled: f32) -> f32 {
        self.grip().map_or(0.0, |g| scrolled - g.scrolled)
    }

    /// Whether a tab or group is being dragged along the strip.
    pub(super) fn reordering(&self) -> bool {
        matches!(
            self.gesture,
            Gesture::Dragging {
                active: ActiveDrag::Tab(TabDragMode::Reorder { .. }) | ActiveDrag::Group(GroupDragActive::Reorder { .. }),
                ..
            }
        )
    }

    /// Whether neighbours should step aside on the strip's reorder spring.
    pub(super) fn reordering_or_pressed(&self) -> bool {
        matches!(self.gesture, Gesture::Pressed { .. }) || self.reordering()
    }

    /// The unit index of the group currently being dragged (reorder or tear-out), if any.
    pub(super) fn dragging_group_unit(&self) -> Option<usize> {
        match &self.gesture {
            Gesture::Dragging {
                active: ActiveDrag::Group(GroupDragActive::Reorder { from_unit, .. } | GroupDragActive::TearOut { from_unit, .. }),
                ..
            } => Some(*from_unit),
            _ => None,
        }
    }

    /// The tab range of the group currently being dragged, if any.
    pub(super) fn dragging_group_range(&self) -> Option<Range<usize>> {
        match &self.gesture {
            Gesture::Dragging {
                active: ActiveDrag::Group(GroupDragActive::Reorder { from, .. } | GroupDragActive::TearOut { from, .. }),
                ..
            } => Some(from.clone()),
            _ => None,
        }
    }

    /// The pointer travel of a torn-out group, if any.
    pub(super) fn torn_group_offset(&self) -> Option<[f32; 2]> {
        match &self.gesture {
            Gesture::Dragging { active: ActiveDrag::Group(GroupDragActive::TearOut { offset, .. }), .. } => Some(*offset),
            _ => None,
        }
    }

    /// The pointer moved `along` and `across` the strip since a tab press (points), `offset` in
    /// both axes. Returns whether the phase changed or the lifted tab moved.
    pub(super) fn follow(&mut self, lane: &Lane, along: f32, across: f32, offset: [f32; 2]) -> bool {
        let torn = self.torn_out();
        let Some(grab) = self.grip() else { return false };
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
        let reordering = torn || self.reordering();
        // dnd-kit's Distance constraint measures the travel either way.
        if !reordering && along.hypot(across) < SLOP {
            return false;
        }
        let (to, delta) = lane.resolve(along);
        let mode = TabDragMode::Reorder { from: lane.index, to, delta, pitch, pinned: lane.pinned };
        self.gesture = Gesture::Dragging { active: ActiveDrag::Tab(mode), grab, lifted: Lifted::default() };
        true
    }

    /// The pointer moved `along` and `across` the strip since a group-header press (points),
    /// `offset` in both axes. Returns whether the phase changed or the lifted group moved.
    pub(super) fn follow_group(&mut self, lane: &GroupLane, along: f32, across: f32, offset: [f32; 2]) -> bool {
        let torn = self.torn_out();
        let Some(grab) = self.grip() else { return false };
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
        let reordering = torn || self.reordering();
        if !reordering && along.hypot(across) < SLOP {
            return false;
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
    pub(super) fn release(&mut self, cancelled: bool, on_target: bool, swallow: bool) -> Release {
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
                Release::GroupReorder { id, from, to, from_group, to_group, tab_ids },
            ),
            Gesture::Dragging {
                active: ActiveDrag::Group(GroupDragActive::TearOut { id, from, tab_ids, offset, .. }),
                grab,
                ..
            } if !cancelled => (
                Gesture::Idle { swallow_click: on_target && !grab.past_slop },
                Release::GroupTearOut { id, range: from, tab_ids, offset },
            ),
            Gesture::Dragging { grab, .. } => (Gesture::Idle { swallow_click: !cancelled && on_target && !grab.past_slop }, Release::None),
            other => (other, Release::None),
        };
        self.gesture = gesture;
        release
    }

    /// How far a break before tab `before` sits from its place, `[x, y]`: with the tabs after a
    /// torn-out tab or group, which close the gap it left. A reorder moves no break, as it stays
    /// between two of them.
    pub(super) fn break_shift(&self, before: usize, vertical: bool) -> [f32; 2] {
        let axis = |along: f32| if vertical { [0.0, along] } else { [along, 0.0] };
        match &self.gesture {
            Gesture::Dragging { active: ActiveDrag::Tab(TabDragMode::TearOut { from, .. }), grab, .. } if before > *from => axis(-grab.pitch),
            Gesture::Dragging { active: ActiveDrag::Group(GroupDragActive::TearOut { from, drag_span, .. }), .. }
                if before >= from.end && (before > from.start || !from.is_empty()) =>
            {
                axis(-*drag_span)
            }
            _ => [0.0; 2],
        }
    }

    /// How far unpinned unit `unit_index` sits from its place during a group drag, `[x, y]`.
    pub(super) fn unit_shift(&self, unit_index: usize, vertical: bool) -> [f32; 2] {
        let axis = |along: f32| if vertical { [0.0, along] } else { [along, 0.0] };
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
                axis(along)
            }
            Gesture::Dragging { active: ActiveDrag::Group(GroupDragActive::TearOut { from_unit, drag_span, offset, .. }), .. } => {
                if unit_index == *from_unit {
                    *offset
                } else if unit_index > *from_unit {
                    axis(-*drag_span)
                } else {
                    [0.0; 2]
                }
            }
            _ => [0.0; 2],
        }
    }

    /// How far a group header at `group_unit` (starting at `group_start`) sits from its place.
    pub(super) fn header_shift(&self, group_unit: usize, group_start: usize, vertical: bool) -> [f32; 2] {
        let axis = |along: f32| if vertical { [0.0, along] } else { [along, 0.0] };
        match &self.gesture {
            Gesture::Dragging { active: ActiveDrag::Group(_), .. } => self.unit_shift(group_unit, vertical),
            Gesture::Dragging { active: ActiveDrag::Tab(TabDragMode::TearOut { from, .. }), grab, .. } if group_start > *from => axis(-grab.pitch),
            _ => [0.0; 2],
        }
    }

    /// How far tab `index` (in optional unpinned unit `unit`) sits from its place, `[x, y]`.
    pub(super) fn tab_shift(&self, index: usize, unit: Option<usize>, vertical: bool) -> [f32; 2] {
        if matches!(self.gesture, Gesture::Dragging { active: ActiveDrag::Group(_), .. }) {
            return unit.map_or([0.0; 2], |u| self.unit_shift(u, vertical));
        }
        let axis = |along: f32| if vertical { [0.0, along] } else { [along, 0.0] };
        match self.gesture {
            Gesture::Dragging { active: ActiveDrag::Tab(TabDragMode::Reorder { from, to, delta, pitch, .. }), .. } => {
                let along = if index == from {
                    delta
                } else if from < index && index <= to {
                    -pitch
                } else if to <= index && index < from {
                    pitch
                } else {
                    0.0
                };
                axis(along)
            }
            Gesture::Dragging { active: ActiveDrag::Tab(TabDragMode::TearOut { from, offset }), grab, .. } => match index {
                i if i == from => offset,
                i if i > from => axis(-grab.pitch),
                _ => [0.0; 2],
            },
            _ => [0.0; 2],
        }
    }
}
