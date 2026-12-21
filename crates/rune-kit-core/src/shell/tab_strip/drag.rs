//! A tab strip's pointer gestures as one explicit state machine, kept in the app's state:
//! `Idle → Pressed → Dragging(Reorder | TearOut) → Dropping → Idle` for both single tabs and tab
//! groups. Beside it, a tab dragged in from another strip (another window's) opens a gap where it
//! would land. Each phase carries only what's true in it (where the press landed, the torn-out
//! rect, a click to swallow after a drag), as Desktop's `pane-drag-machine.ts` does for its
//! panes' tabs.

use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use super::group::GroupLane;

mod drop_onto;
mod incoming;
mod motion;
mod phase;
mod shift;

pub(super) use drop_onto::{
    DEFAULT_DROP_ONTO_DWELL, DROP_ONTO_DRAGGED_OPACITY, DROP_ONTO_DRAGGED_SCALE, DROP_TARGET_BORDER_WIDTH,
    DROP_TARGET_FILL_ALPHA, cross_axis_contains, resolve_incoming_band_index, resolve_incoming_drop_onto,
    step_incoming_dwell, validate_drop_onto, validate_group_reorder, validate_group_tear_out, validate_tab_reorder,
    validate_tab_tear_out,
};

#[cfg(test)]
pub(super) use drop_onto::{unit_partition_from_breaks, unpinned_units};
use self::drop_onto::{DropOntoDwell, IncomingDwell, resolve_in_strip_drop_onto, step_in_strip_dwell};
use self::incoming::Incoming;

/// Points the pointer travels before a press becomes a reorder (a finger's 8 points are the
/// runtime's touch slop, which holds its moves back until then, as dnd-kit's touch constraint).
pub(super) const SLOP: f32 = 4.0;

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
    /// Holds the proportional shrink ratio while closing tabs under `intrinsic_widths(true)`.
    ratio_lock: Option<f32>,
    hovered: Option<String>,
    /// A tab dragged from another strip hovers here ([`Self::set_incoming`]).
    incoming: Incoming,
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
    Dragging { active: ActiveDrag, grab: Grab, lifted: Lifted, drop_onto: DropOntoDwell },
    Dropping { drop: DropState, swallow_click: bool },
}

impl Default for Gesture {
    fn default() -> Self { Self::Idle { swallow_click: false } }
}

#[derive(Clone, Debug, PartialEq)]
enum PressTarget {
    Tab { id: String, index: usize, pinned: bool, tab_pitch: f32 },
    Group { id: String },
}

#[derive(Clone, Debug, PartialEq)]
enum ActiveDrag {
    Tab { id: String, mode: TabDragMode },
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
    /// Press offset along the strip's logical axis from the grabbed tab's leading edge.
    grab_along: f32,
    scrolled: f32,
    pitch: f32,
    /// Points the pointer travels before a press becomes a drag (matches `El::click_slop`).
    slop: f32,
    /// Crossed the runtime's click slop on either axis, so no `on_press` follows the release.
    past_slop: bool,
    /// Horizontal strip laid out right-to-left (`!vertical && direction == Rtl`).
    rtl_x: bool,
    /// `Drag(Down)` already fired `on_select` for this press.
    selected_on_down: bool,
    /// `on_press` already ran on mouse-down (`El::press_on_down`), so release queues no `on_press`.
    pressed_on_down: bool,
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

pub use rune_headless::TearOutSpec;

/// One tab's place in the gesture: its index, the range it reorders in, its own pitch, and the
/// strip's per-tab pitches and drop-onto settings.
#[derive(Clone, Debug)]
pub(super) struct Lane {
    pub index: usize,
    /// The partition it stays in: `lo..hi`.
    pub lo: usize,
    pub hi: usize,
    pub pitch: f32,
    pub gap: f32,
    /// Leading reach padding inside this tab's slot (`gap / 2.0` on non-first vertical slots, `0.0` horizontally).
    pub lead_pad: f32,
    pub pitches: Rc<[f32]>,
    pub drop_onto_dwell: Duration,
    pub pinned: bool,
    pub tear: Option<TearOutSpec>,
    pub slop: f32,
}

impl Lane {
    /// Whether `along` is still over this partition (within one tab pitch of either end).
    fn over(&self, along: f32) -> bool {
        let (min_d, max_d) = rune_headless::tab_strip::lane_delta_bounds(&self.pitches, self.index, self.lo, self.hi);
        rune_headless::tab_strip::is_over_lane(along, min_d, max_d, self.pitch)
    }

    /// Resolves pointer travel `along` into `(to, clamped_delta)` using each neighbour's own
    /// midpoint, matching [`GroupLane::resolve`] for variable-width tabs.
    fn resolve(&self, along: f32) -> (usize, f32) {
        rune_headless::tab_strip::resolve_reorder_slot(&self.pitches, self.index, self.lo, self.hi, along)
    }

    /// Resolves whether the pointer lies in the middle 50% band of another eligible tab in this
    /// lane's partition, using live per-tab eligibility flags `allow`.
    fn resolve_drop_onto(&self, allow: &[bool], grab_along: f32, along: f32) -> Option<usize> {
        resolve_in_strip_drop_onto(&self.pitches, allow, self.index, self.lo, self.hi, self.gap, grab_along, along)
    }
}

pub(super) struct GroupReorderRelease {
    pub(super) id: String,
    pub(super) to: usize,
    pub(super) to_group: usize,
}

pub(super) struct GroupTearOutRelease {
    pub(super) id: String,
    pub(super) offset: [f32; 2],
}

/// What a release did.
pub(super) enum Release {
    None,
    /// A press that never became a drag.
    Click,
    Reorder { to: usize },
    /// Latched drop-onto target tab ID, revalidated against the live strip snapshot on release.
    DropOnto(Box<str>),
    TearOut { offset: [f32; 2] },
    GroupReorder(Box<GroupReorderRelease>),
    GroupTearOut(Box<GroupTearOutRelease>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Release>() <= 24);

impl TabDragState {
    pub fn new() -> Self {
        Self::default()
    }
    /// Records that `Drag(Down)` already selected the pressed tab so a paired `press_on_down`
    /// `on_press` in the same gesture does not invoke `on_select` a second time.
    pub(super) fn note_selected_on_down(&mut self) {
        if let Gesture::Pressed { grab, .. } = &mut self.gesture { grab.selected_on_down = true; }
    }
    /// The click that follows a drag released over its own tab or header, or a paired mouse-down
    /// `press_on_down` event when `from_pointer` is true: true once, and the click does nothing.
    pub(super) fn take_swallowed_press(&mut self, from_pointer: bool) -> bool {
        match &mut self.gesture {
            Gesture::Idle { swallow_click } => std::mem::take(swallow_click),
            Gesture::Pressed { grab, .. } if from_pointer => {
                grab.pressed_on_down = true;
                std::mem::take(&mut grab.selected_on_down)
            }
            _ => false,
        }
    }
    /// The click that follows a drag released over its own tab or header: true once, and the click does nothing.
    pub(super) fn take_swallowed_click(&mut self) -> bool { self.take_swallowed_press(false) }
    /// The strip's `on_reorder` or `on_group_reorder` moved the dropped item: the gesture is over.
    pub(super) fn dropped(&mut self) {
        if let Gesture::Dropping { swallow_click, .. } = self.gesture { self.gesture = Gesture::Idle { swallow_click }; }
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
        self.ratio_lock = None;
        self.width_lock.take().is_some()
    }
    pub(super) fn set_ratio_lock(&mut self, ratio: Option<f32>) {
        self.ratio_lock = ratio;
    }
    pub(super) fn ratio_lock(&self) -> Option<f32> {
        self.width_lock.and(self.ratio_lock)
    }
    pub(super) fn report_rect(&mut self, rect: [f32; 4]) {
        if let Gesture::Dragging {
            active: ActiveDrag::Tab { mode: TabDragMode::TearOut { .. }, .. } | ActiveDrag::Group(GroupDragActive::TearOut { .. }),
            lifted,
            ..
        } = &mut self.gesture
        {
            lifted.rect = Some(rect);
        }
    }
    /// The lifted tab or group header's layout rect `[x, y, w, h]` in window points, once reported.
    pub(super) fn lifted_rect(&self) -> Option<[f32; 4]> {
        match &self.gesture {
            Gesture::Dragging { lifted, .. } => lifted.rect,
            _ => None,
        }
    }

    fn grip(&self) -> Option<Grab> {
        match &self.gesture {
            Gesture::Pressed { grab, .. } | Gesture::Dragging { grab, .. } => Some(*grab),
            _ => None,
        }
    }

    /// Where the press landed in the tab or group header, in its own points.
    pub(super) fn grab(&self) -> [f32; 2] {
        self.grip().map_or([0.0; 2], |g| g.at)
    }

    /// Whether the active gesture runs in a horizontal right-to-left strip.
    pub(super) fn is_rtl_x(&self) -> bool {
        self.grip().is_some_and(|g| g.rtl_x)
    }

    /// The press landed at `grab` in a tab (`grab_along` from its leading edge along the strip),
    /// with the strip scrolled `scrolled` along itself.
    pub(super) fn press(&mut self, id: &str, lane: &Lane, grab: [f32; 2], grab_along: f32, scrolled: f32, rtl_x: bool) {
        let grab = Grab { at: grab, grab_along, scrolled, pitch: lane.pitch, slop: lane.slop, past_slop: false, rtl_x, selected_on_down: false, pressed_on_down: false };
        self.gesture = Gesture::Pressed {
            target: PressTarget::Tab { id: id.to_owned(), index: lane.index, pinned: lane.pinned, tab_pitch: lane.pitch },
            grab,
        };
    }

    /// The press landed at `grab` in a group header, with the strip scrolled `scrolled` along itself.
    pub(super) fn press_group(&mut self, lane: &GroupLane, grab: [f32; 2], scrolled: f32, rtl_x: bool) {
        let grab = Grab { at: grab, grab_along: 0.0, scrolled, pitch: lane.drag_span, slop: lane.slop, past_slop: false, rtl_x, selected_on_down: false, pressed_on_down: false };
        self.gesture = Gesture::Pressed { target: PressTarget::Group { id: lane.id.clone() }, grab };
    }

    /// Records pointer travel `offset` since the press, to know whether the runtime will suppress
    /// the release's `on_press`.
    pub(super) fn note_travel(&mut self, offset: [f32; 2]) {
        if !(offset[0].is_finite() && offset[1].is_finite()) {
            return;
        }
        match &mut self.gesture {
            Gesture::Pressed { grab, .. } | Gesture::Dragging { grab, .. } => {
                if offset[0].abs() > grab.slop || offset[1].abs() > grab.slop {
                    grab.past_slop = true;
                }
            }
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
                active: ActiveDrag::Tab { mode: TabDragMode::Reorder { .. }, .. } | ActiveDrag::Group(GroupDragActive::Reorder { .. }),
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
}
