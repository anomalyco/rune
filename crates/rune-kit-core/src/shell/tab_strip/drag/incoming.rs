//! The tab dragged in from another strip, hovering over a [`TabDragState`] at a point.

use std::cell::Cell;
use std::rc::Rc;

use super::{Gesture, TabDragState};

/// A tab dragged in from another strip (another window's), as one mode: no tab, or one hovering
/// at a point in this window's points with the slot the strip opened its gap at.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Incoming {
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

impl TabDragState {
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
        if let Incoming::Landing { slot, gap, .. } = &mut self.incoming {
            slot.set(Some(slot_at));
            *gap = Some((slot_at, pitch));
        }
    }
}
