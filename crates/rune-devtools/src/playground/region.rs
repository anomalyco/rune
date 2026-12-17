//! Which of the playground's three columns has the keyboard: the story list, the stage or the
//! side column. One at a time, and only it gets keys: the list its arrows, letters and triggers,
//! the side column its controls, variants' digits and `side_keys` hook, the stage the story's
//! own keys. A click in a column, or focus moving into one, gives it the keyboard.
//!
//! [`Keyboard`] is the one place that remembers it: the column, whether focus is on the slot
//! that takes the story's keys, and the focus it last took.

use super::*;

#[doc(hidden)] pub use crate::runtime::driver::{Moved, Region};

/// Which column has the keyboard, whether focus is on the open story's slot, and the focus it
/// last took as a move: one that only a hover moved (a row under the pointer) is passed over
/// rather than taken as one. The slot goes by focus alone: a click elsewhere that leaves focus
/// on it, as a link's does, leaves it its keys and its mark.
#[derive(Clone, Default)]
#[doc(hidden)] pub struct Keyboard {
    region: Region,
    slot_focused: bool,
    seen: Option<String>,
}

impl Keyboard {
    #[doc(hidden)] pub fn region(&self) -> Region {
        self.region
    }

    /// Whether focus is on the open story's slot, whose view marks what its keys move.
    #[doc(hidden)] pub fn slot_focused(&self) -> bool {
        self.slot_focused
    }

    /// Whether `focus` is the focus it last took, so a look at it has nothing to do.
    #[doc(hidden)] pub fn saw(&self, focus: Option<&str>) -> bool {
        self.seen.as_deref() == focus
    }

    /// Applies `moved`; true when the column or the slot changed.
    #[doc(hidden)] pub fn step(&mut self, moved: Moved) -> bool {
        let before = (self.region, self.slot_focused);
        match moved {
            Moved::Give { region, seen } => {
                self.region = region;
                self.seen = seen;
            }
            Moved::Hold(region) => self.region = region,
            Moved::Resume { region, back } => {
                self.region = region;
                if back.is_some() { self.seen = back; }
            }
            // Focus leaving every column keeps the one that has the keyboard, and a hover takes
            // no keys: neither moves a column.
            Moved::Focus { focus, region } if self.seen != focus => {
                self.seen = focus;
                if let Some(region) = region { self.region = region; }
            }
            Moved::Focus { .. } => {}
            Moved::Slot(slot) => self.slot_focused = slot,
            Moved::Closed => self.region = Region::List,
        }
        (self.region, self.slot_focused) != before
    }
}

impl LiveCore {
    #[doc(hidden)] pub fn region(&self) -> Region {
        self.keyboard.region()
    }

    /// Whether the keyboard is on the side column's slot, whose view marks what its keys move.
    #[doc(hidden)] pub fn side_active(&self) -> bool {
        self.keyboard.slot_focused()
    }

    /// Whether `focus` is the focus the keyboard last took.
    #[doc(hidden)] pub fn saw_focus(&self, focus: Option<&str>) -> bool {
        self.keyboard.saw(focus)
    }

    /// Moves the keyboard; true when that changed what the columns draw.
    #[doc(hidden)] pub fn moved(&mut self, moved: Moved) -> bool {
        self.keyboard.step(moved)
    }

    /// The column at window point `x`, in a window `width` wide.
    #[doc(hidden)] pub fn region_at(&self, x: f32, width: f32) -> Region {
        let (sidebar_w, side_w) = self.widths(width);
        if x < sidebar_w + 1.0 {
            Region::List
        } else if x >= width - side_w {
            Region::Side
        } else {
            Region::Stage
        }
    }
}
