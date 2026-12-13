//! The tab dragged in from another strip, hovering over a [`TabDragState`] at a point.

use std::cell::Cell;
use std::rc::Rc;

use super::{Gesture, IncomingDwell, TabDragState};

/// A tab dragged in from another strip (another window's), as one mode: no tab, or one hovering
/// at a point in this window's points with the slot or drop-onto target the strip resolved.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Incoming {
    #[default]
    None,
    Landing {
        point: [f32; 2],
        /// The slot the strip opens its gap at for the incoming tab, as it last built; shared
        /// with the copy the strip builds from, which finds it. Mutually exclusive with `target`.
        slot: Rc<Cell<Option<usize>>>,
        /// The tab index targeted for drop-onto once dwell latches; shared with the copy the strip
        /// builds from. Mutually exclusive with `slot`.
        target: Rc<Cell<Option<usize>>>,
        /// Dwell state tracking the middle-band hover timer for incoming drags.
        dwell: Rc<Cell<IncomingDwell>>,
        /// In the copy the strip builds from: the incoming tab's slot and the gap's length.
        gap: Option<(usize, f32)>,
    },
}

impl Incoming {
    fn landing(point: [f32; 2]) -> Self {
        Incoming::Landing {
            point,
            slot: Rc::new(Cell::new(None)),
            target: Rc::new(Cell::new(None)),
            dwell: Rc::new(Cell::new(IncomingDwell::Idle)),
            gap: None,
        }
    }
    /// Where the tab hovers, only while no gesture of the strip's own is running.
    fn point(&self) -> Option<[f32; 2]> {
        match self {
            Incoming::Landing { point, .. } => Some(*point),
            Incoming::None => None,
        }
    }
}

impl TabDragState {
    /// A tab dragged from another strip (another window's) is over this one at `point`, in this
    /// window's points, or has left it (`None`): the tabs past the slot it would land in step
    /// aside on the strip's reorder spring, as they do for a tab dragged within the strip, and
    /// close again when it leaves. When drop-onto is enabled on the hovered tab and dwell latches,
    /// the gap closes and [`Self::incoming_target`] reports that tab instead of
    /// [`Self::incoming_slot`].
    pub fn set_incoming(&mut self, point: Option<[f32; 2]>) {
        match (point, &mut self.incoming) {
            (Some(point), Incoming::Landing { point: at, .. }) => *at = point,
            (Some(point), Incoming::None) => self.incoming = Incoming::landing(point),
            (None, incoming) => {
                if let Incoming::Landing { slot, target, dwell, .. } = incoming {
                    slot.set(None);
                    target.set(None);
                    dwell.set(IncomingDwell::Idle);
                }
                *incoming = Incoming::None;
            }
        }
    }
    /// Where the incoming tab lands if it's let go now: the slot the strip opened its gap at, from
    /// the tabs' own lengths and the strip's scroll, as the strip last built. `None` before the
    /// strip built with it, while targeting onto a tab ([`Self::incoming_target`]), or once it
    /// left.
    pub fn incoming_slot(&self) -> Option<usize> {
        if !matches!(self.gesture, Gesture::Idle { .. }) {
            return None;
        }
        match &self.incoming {
            Incoming::Landing { slot, .. } => slot.get(),
            Incoming::None => None,
        }
    }
    /// The tab index an incoming drag targets for drop-onto once hover dwell latches on its middle
    /// band. Mutually exclusive with [`Self::incoming_slot`]: returns `None` while opening a slot
    /// gap, before dwell latches, during an in-strip gesture, or once the incoming drag leaves.
    pub fn incoming_target(&self) -> Option<usize> {
        if !matches!(self.gesture, Gesture::Idle { .. }) {
            return None;
        }
        match &self.incoming {
            Incoming::Landing { target, .. } => target.get(),
            Incoming::None => None,
        }
    }
    pub(in super::super) fn incoming(&self) -> Option<[f32; 2]> {
        self.incoming.point().filter(|_| matches!(self.gesture, Gesture::Idle { .. }))
    }
    /// Whether the strip opened a gap for an incoming tab: its tabs step aside on the reorder spring.
    pub(in super::super) fn gap_open(&self) -> bool {
        matches!(self.incoming, Incoming::Landing { gap: Some(_), .. })
    }
    /// The incoming tab's slot and length, in the copy the strip builds from.
    pub(in super::super) fn gap(&self) -> Option<(usize, f32)> {
        match &self.incoming {
            Incoming::Landing { gap, .. } => *gap,
            Incoming::None => None,
        }
    }
    /// In the copy the strip builds from: the incoming tab lands at `slot`, `pitch` long.
    pub(in super::super) fn open_gap(&mut self, slot_at: usize, pitch: f32) {
        if let Incoming::Landing { slot, target, gap, .. } = &mut self.incoming {
            target.set(None);
            slot.set(Some(slot_at));
            *gap = Some((slot_at, pitch));
        }
    }
    pub(super) fn incoming_dwell(&self) -> IncomingDwell {
        match &self.incoming {
            Incoming::Landing { dwell, .. } => dwell.get(),
            Incoming::None => IncomingDwell::Idle,
        }
    }
    pub(super) fn set_incoming_dwell(&self, state: IncomingDwell) {
        if let Incoming::Landing { dwell, .. } = &self.incoming {
            dwell.set(state);
        }
    }
    /// Latches `index` as the incoming drop-onto target, closing any open slot gap.
    pub(super) fn latch_incoming_target(&mut self, index: usize) {
        if let Incoming::Landing { slot, target, dwell, gap, .. } = &mut self.incoming {
            slot.set(None);
            target.set(Some(index));
            dwell.set(IncomingDwell::Latched { index });
            *gap = None;
        }
    }
    /// Called when the incoming-dwell sentinel's timer finishes for `token`. Latches the pending
    /// incoming target if `token` still matches the armed dwell, returning `true` when latched.
    pub(in super::super) fn complete_incoming_dwell(&mut self, token: u64) -> bool {
        if !matches!(self.gesture, Gesture::Idle { .. }) {
            return false;
        }
        if let Incoming::Landing { slot, target, dwell, gap, .. } = &mut self.incoming
            && let IncomingDwell::Armed { index, token: armed } = dwell.get()
            && armed == token
        {
            slot.set(None);
            target.set(Some(index));
            dwell.set(IncomingDwell::Latched { index });
            *gap = None;
            return true;
        }
        false
    }
}
