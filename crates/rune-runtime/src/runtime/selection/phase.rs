//! What selectable text holds: nothing, a selection, or a selection a held press is extending.
//! A press, a drag, a release and the ways a selection is made at once or cleared are events, and
//! [`step`] moves between the three; what resolving the selection's texts asks for afterwards
//! (pinning its virtual rows, sealing the texts between its ends) comes back as effects.
use rune_core::fx::{FxHashMap, FxHashSet};

use crate::machine::Effects;

use super::Unit;
use super::virtual_selection::VirtualEnd;

/// Generation stamp validating [`GroupBandCache`] for one static `selection_group` layout.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct GroupBandStamp {
    pub(crate) group_id: crate::NodeId,
    pub(crate) group_slot: usize,
    pub(crate) nodes_gen: u64,
    pub(crate) commit_gen: u64,
    pub(crate) drawn_gen: u64,
    pub(crate) hit_geom_gen: u64,
    pub(crate) presence_gen: u64,
    pub(crate) frame_land_gen: u64,
    pub(crate) store_mut_gen: u64,
    pub(crate) touch_seq: u64,
    pub(crate) focus_gen: u64,
    pub(crate) spatial_hash: u64,
    pub(crate) scale_bits: u32,
    pub(crate) focus_keyboard: bool,
}

/// Cached sorted visible text boxes and merged horizontal bands for `RuntimeCore::group_point`,
/// reused across static `selection_group` pointer moves and released on rest.
#[derive(Default)]
pub(crate) struct GroupBandCache {
    pub(crate) stamp: Option<GroupBandStamp>,
    pub(crate) boxes: Vec<(usize, [f32; 4])>,
    pub(crate) bands: Vec<(f32, f32, usize, usize)>,
}

/// The selectable-text side of the runtime: the selection's phase, the run of presses that makes
/// double and triple clicks, Shift as the host last reported it, and where Select All goes with
/// no selection.
#[doc(hidden)] pub struct TextSel {
    #[doc(hidden)] pub phase: Phase,
    /// The run of presses on selectable text.
    #[doc(hidden)] pub presses: crate::runtime::press_run::PressRun,
    /// Shift is held (from the host's modifier events), so a press extends the selection.
    #[doc(hidden)] pub shift: bool,
    #[doc(hidden)] pub pick: crate::runtime::select_all::Pick, // where Select All goes with no selection
    /// Hashes of mounted rows strictly between the selection's anchor and focus in a virtual
    /// list. It sits beside the phase so a new selection clears it in place and keeps its
    /// buckets; with nothing selected it's empty.
    #[doc(hidden)] pub mounted_between: FxHashMap<String, u64>,
    /// The list scrolling while the held pointer stays at its edge.
    #[doc(hidden)] pub edge: super::edge_scroll::EdgeScroll,
    /// Sticky horizontal column (unscrolled layout points) kept across Up/Down/PageUp/PageDown
    /// caret-browsing steps.
    #[doc(hidden)] pub goal_x: Option<f32>,
    /// Visual-line / bidi affinity of the caret-browsing focus byte.
    #[doc(hidden)] pub affinity: crate::text::Affinity,
    /// Explicit state machine for caret-browsing moves crossing into unmounted virtual rows.
    #[doc(hidden)] pub pending_move: super::caret_browse::pending::State,
    /// Pollable monotonic revision bumped whenever the active selection changes, clamps, or drops.
    #[doc(hidden)] pub revision: u64,
    /// Monotonic revision bumped whenever host-driven edge scrolling moves a scroll viewport.
    #[doc(hidden)] pub edge_scroll_rev: u64,
    /// Accumulated view-point scroll delta `[dx, dy]` from host-driven edge scrolling.
    #[doc(hidden)] pub host_scroll_delta: [f32; 2],
    /// Canonical tree paths of `El::selection_group` nodes whose Rune highlight and selectable
    /// `touch_selection_snapshot` are hidden while an embedding host draws native selection UI.
    #[doc(hidden)] pub hidden_ui_groups: FxHashSet<String>,
    /// Active frozen read-only text snapshots (`El::freeze_while_selected`), keyed by path.
    #[doc(hidden)] pub frozen_texts: super::freeze::FrozenMap,
    /// Set only when releasing a frozen snapshot that had deferred app commit changes, so the
    /// current commit/frame runs one immediate reveal pass without altering default commit paths.
    #[doc(hidden)] pub unfroze_dirty: bool,
    /// Mounted node IDs released from frozen snapshots with deferred commit changes, whose own
    /// layout frame snaps on the next `apply` without snapping unrelated sibling animations.
    #[doc(hidden)] pub unfroze_ids: Vec<crate::NodeId>,
    /// Cached sorted visible boxes and horizontal bands for the last static `group_point` query.
    pub(crate) group_bands: GroupBandCache,
}

impl TextSel {
    #[inline]
    #[doc(hidden)] pub fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    #[inline]
    #[doc(hidden)] pub fn take_unfroze_dirty(&mut self) -> bool {
        std::mem::take(&mut self.unfroze_dirty)
    }

    /// Clears cached `selection_group` hit-band tables and releases their heap capacity.
    #[inline]
    pub(crate) fn rest(&mut self) {
        self.group_bands.stamp = None;
        self.group_bands.boxes.clear();
        self.group_bands.boxes.shrink_to_fit();
        self.group_bands.bands.clear();
        self.group_bands.bands.shrink_to_fit();
    }
}

impl Default for TextSel {
    fn default() -> Self {
        Self {
            phase: Phase::default(),
            presses: Default::default(),
            shift: false,
            pick: Default::default(),
            mounted_between: FxHashMap::default(),
            edge: Default::default(),
            goal_x: None,
            affinity: crate::text::Affinity::Downstream,
            pending_move: super::caret_browse::pending::State::Idle,
            revision: 0,
            edge_scroll_rev: 0,
            host_scroll_delta: [0.0, 0.0],
            hidden_ui_groups: FxHashSet::default(),
            frozen_texts: FxHashMap::default(),
            unfroze_dirty: false,
            unfroze_ids: Vec::new(),
            group_bands: GroupBandCache::default(),
        }
    }
}

/// How a [`Phase::Armed`] press waits for drag motion before starting a selection drag.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Arm {
    /// A list-marker press: drags on any move without slop and keeps a focused caret-browsing
    /// host's collapsed caret on a bare click.
    Marker,
    /// A press on an inline link or an element with `El::click_slop`: waits for the held press
    /// to cross its click slop (`Held::moved`).
    HeldSlop,
    /// A non-touch primary press on empty whitespace inside an `El::selection_group(true)`:
    /// waits for pointer travel past `CLICK_SLOP` from `(x, y)` (whether or not a primary target
    /// holds the press) and clears to `Phase::Empty` on a bare click.
    GroupSpace(f32, f32),
}

#[derive(Default)]
#[doc(hidden)] pub enum Phase {
    /// No text holds a selection.
    #[default]
    Empty,
    /// A selection no press is making.
    Placed(Box<Selection>),
    /// A selection last stepped by keyboard `Shift`+navigation, kept extendable even while
    /// transiently crossing `anchor == focus` until cleared or replaced.
    Keyboard(Box<Selection>),
    /// A primary press armed a drag anchored at `selection.origin` without placing a selection or
    /// moving any caret unless the pointer drags (following `arm`). `prior` keeps a collapsed caret
    /// to restore on a bare click when `arm` preserves it.
    Armed { selection: Box<Selection>, prior: Option<Box<Selection>>, arm: Arm },
    /// The held press is extending this selection by `unit`, keeping whole the unit it began on
    /// (`Selection::origin`).
    Dragging { selection: Box<Selection>, unit: Unit },
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Phase>() <= 32);

impl Phase {
    #[doc(hidden)] pub fn selection(&self) -> Option<&Selection> {
        match self {
            Phase::Empty | Phase::Armed { .. } => None,
            Phase::Placed(s) | Phase::Keyboard(s) | Phase::Dragging { selection: s, .. } => Some(s.as_ref()),
        }
    }

    #[doc(hidden)] pub fn selection_mut(&mut self) -> Option<&mut Selection> {
        match self {
            Phase::Empty | Phase::Armed { .. } => None,
            Phase::Placed(s) | Phase::Keyboard(s) | Phase::Dragging { selection: s, .. } => Some(s.as_mut()),
        }
    }

    /// Whether the current selection was last stepped with keyboard `Shift`+navigation.
    #[doc(hidden)] pub fn keyboard_extended(&self) -> bool {
        matches!(self, Phase::Keyboard(_))
    }

    /// The held press is extending the selection.
    #[doc(hidden)] pub fn dragging(&self) -> bool { matches!(self, Phase::Dragging { .. }) }

    /// A held press is actively dragging or armed on a list marker waiting for drag motion.
    #[doc(hidden)] pub fn drag_active(&self) -> bool {
        matches!(self, Phase::Dragging { .. } | Phase::Armed { .. })
    }

    /// Active drag selection, granularity, and armed mode (`None` while dragging,
    /// `Some(arm)` while armed).
    #[doc(hidden)] pub fn drag_selection(&self) -> Option<(&Selection, Unit, Option<Arm>)> {
        match self {
            Phase::Dragging { selection, unit } => Some((selection.as_ref(), *unit, None)),
            Phase::Armed { selection, arm, .. } => Some((selection.as_ref(), Unit::Char, Some(*arm))),
            Phase::Empty | Phase::Placed(_) | Phase::Keyboard(_) => None,
        }
    }

    /// Shifts an armed group-space press origin when the host moves its window by `(dx, dy)`.
    #[inline]
    #[doc(hidden)] pub fn window_moved(&mut self, dx: f32, dy: f32) {
        if let Phase::Armed { arm: Arm::GroupSpace(ax, ay), .. } = self {
            *ax -= dx;
            *ay -= dy;
        }
    }
}

/// A selection: its anchor in one text and its focus in the same text or, in `far`, another text
/// of its selection group.
#[doc(hidden)] pub struct Selection {
    /// The text holding the anchor, and its content when last seen.
    #[doc(hidden)] pub path: String,
    #[doc(hidden)] pub content: String,
    #[doc(hidden)] pub anchor: usize,
    /// An offset into the anchor's text, or into `far`'s when that's set.
    #[doc(hidden)] pub focus: usize,
    /// The range of the unit the press that made it began on, which a drag keeps whole.
    #[doc(hidden)] pub origin: (usize, usize),
    /// Virtual-list row identity of the anchor when inside a virtual list.
    #[doc(hidden)] pub anchor_end: Option<VirtualEnd>,
    /// The text holding the focus when it's another text of the anchor's selection group.
    #[doc(hidden)] pub far: Option<Far>,
    /// A hash of the texts strictly between the anchor's and the focus's (their paths and
    /// content), taken when the selection changes, so a commit that rewrites, adds or removes
    /// one drops it.
    #[doc(hidden)] pub between: u64,
    /// True when installed by an embedding host via `Runtime::set_virtual_selection`: unmounted
    /// endpoints stay symbolic (never pinned/built per commit) and kept/reused row keys clamp on
    /// mount or copy instead of dropping on content edits.
    #[doc(hidden)] pub host_owned: bool,
}

impl Selection {
    /// `anchor..focus` in text `path` reading `content`, made from the unit range `origin`.
    #[doc(hidden)] pub fn new(path: String, content: String, (anchor, focus): (usize, usize), origin: (usize, usize)) -> Self {
        Self { path, content, anchor, focus, origin, anchor_end: None, far: None, between: 0, host_owned: false }
    }
}

/// The text of the anchor's group holding a selection's focus.
#[doc(hidden)] pub struct Far {
    /// Its path and content when last seen.
    #[doc(hidden)] pub path: String,
    #[doc(hidden)] pub content: String,
    /// Its virtual-list row identity when inside a virtual list.
    #[doc(hidden)] pub end: Option<VirtualEnd>,
}

impl Far {
    #[doc(hidden)] pub fn new(path: String, content: String) -> Self { Self { path, content, end: None } }
}

/// Where a drag's focus landed: the anchor's text, or another text of its group.
#[doc(hidden)] pub enum Reach<'a> {
    Anchor,
    Far { path: &'a str, content: &'a str },
}

#[doc(hidden)] pub enum Event<'a> {
    /// A primary press placed a new selection, `origin` in text `path`, to be extended by `unit`.
    Press { path: String, content: String, unit: Unit, origin: (usize, usize) },
    /// A primary press armed a drag anchored at byte `at` of `path` with `arm` semantics.
    Arm { path: String, content: String, at: usize, arm: Arm },
    /// A Shift-press keeps the anchor and moves the focus to `focus`, in `far` or the anchor's
    /// text; the drag that follows extends by character.
    Extend { focus: usize, far: Option<Far> },
    /// Resumes extending a placed selection by `unit` (used when a touch long-press on selectable
    /// text keeps the finger down and drags past touch slop).
    ResumeDrag { unit: Unit },
    /// The held press moved the selection's ends to `anchor` and `focus`, the focus in `reach`.
    Drag { anchor: usize, focus: usize, reach: Reach<'a> },
    /// The press ended: released, cancelled, lost, or taken by a draggable row.
    Release,
    /// Caret-browsing `Shift`+movement keeps the anchor and moves the focus to `focus` in `far`
    /// (or the anchor's text), staying placed rather than dragging.
    SetFocus { focus: usize, far: Option<Far> },
    /// A selection made at once: Select All, `Tx::select_text`, a secondary press's word.
    Select(Selection),
    /// The selection goes.
    Clear,
}

/// What the runtime does after a step, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// Re-pin the virtual rows the selection's ends are in.
    SyncPins,
    /// The selection changed shape: re-pin and hash the texts between its ends.
    Seal,
}

#[doc(hidden)] pub fn step(phase: &mut Phase, event: Event<'_>) -> Effects<Effect> {
    match event {
        Event::Press { path, content, unit, origin } => {
            *phase = Phase::Dragging { selection: Box::new(Selection::new(path, content, origin, origin)), unit };
            Effects::one(Effect::Seal)
        }
        Event::Arm { path, content, at, arm } => {
            let prior = match (arm, std::mem::take(phase)) {
                (Arm::GroupSpace(..), _) => None,
                (_, Phase::Placed(prev) | Phase::Keyboard(prev))
                    if prev.anchor == prev.focus && prev.far.is_none() =>
                {
                    Some(prev)
                }
                _ => None,
            };
            *phase = Phase::Armed { selection: Box::new(Selection::new(path, content, (at, at), (at, at))), prior, arm };
            Effects::one(Effect::SyncPins)
        }
        Event::Extend { focus, far } => {
            let (Phase::Placed(selection) | Phase::Keyboard(selection) | Phase::Dragging { selection, .. }) = std::mem::take(phase) else {
                return Effects::none();
            };
            let mut selection = selection;
            selection.origin = (selection.anchor, selection.anchor);
            selection.focus = focus;
            selection.far = far;
            *phase = Phase::Dragging { selection, unit: Unit::Char };
            Effects::one(Effect::Seal)
        }
        Event::ResumeDrag { unit } => {
            let (Phase::Placed(selection) | Phase::Keyboard(selection) | Phase::Dragging { selection, .. }) = std::mem::take(phase) else {
                return Effects::none();
            };
            *phase = Phase::Dragging { selection, unit };
            Effects::none()
        }
        Event::Drag { anchor, focus, reach } => {
            if let Phase::Armed { .. } = phase {
                if anchor == focus && matches!(reach, Reach::Anchor) {
                    return Effects::none();
                }
                if let Phase::Armed { mut selection, .. } = std::mem::take(phase) {
                    (selection.anchor, selection.focus) = (anchor, focus);
                    selection.far = match reach {
                        Reach::Anchor => None,
                        Reach::Far { path, content } => Some(Far::new(path.to_owned(), content.to_owned())),
                    };
                    *phase = Phase::Dragging { selection, unit: Unit::Char };
                    return Effects::one(Effect::Seal);
                }
            }
            let Phase::Dragging { selection: sel, .. } = phase else { return Effects::none() };
            let same_far = match reach {
                Reach::Anchor => sel.far.is_none(),
                Reach::Far { path, .. } => sel.far.as_ref().is_some_and(|f| f.path == path),
            };
            if (sel.anchor, sel.focus) == (anchor, focus) && same_far { return Effects::none(); }
            (sel.anchor, sel.focus) = (anchor, focus);
            match reach {
                Reach::Anchor => sel.far = None,
                Reach::Far { path, content } if !same_far => sel.far = Some(Far::new(path.to_owned(), content.to_owned())),
                Reach::Far { .. } => {}
            }
            Effects::one(if same_far { Effect::SyncPins } else { Effect::Seal })
        }
        Event::Release => {
            match std::mem::take(phase) {
                Phase::Dragging { selection, .. } => {
                    *phase = Phase::Placed(selection);
                    Effects::none()
                }
                Phase::Armed { prior, .. } => {
                    *phase = prior.map_or(Phase::Empty, Phase::Placed);
                    Effects::one(Effect::SyncPins)
                }
                other => {
                    *phase = other;
                    Effects::none()
                }
            }
        }
        Event::SetFocus { focus, far } => {
            let (Phase::Placed(selection) | Phase::Keyboard(selection) | Phase::Dragging { selection, .. }) = std::mem::take(phase) else {
                return Effects::none();
            };
            let mut selection = selection;
            selection.origin = (selection.anchor, selection.anchor);
            selection.focus = focus;
            selection.far = far;
            *phase = Phase::Keyboard(selection);
            Effects::one(Effect::Seal)
        }
        Event::Select(selection) => {
            *phase = Phase::Placed(Box::new(selection));
            Effects::one(Effect::Seal)
        }
        Event::Clear => {
            *phase = Phase::Empty;
            Effects::one(Effect::SyncPins)
        }
    }
}
