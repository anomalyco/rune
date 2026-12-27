//! The side a diff's text selection copies: the code the pointer is over, held to the side a
//! press started on while the pointer drags across to the other.
use rune_core::SmallVec;

use super::Side;
use super::state::CompactDiffKey;

/// Inline-stored `(side, row_key)` cell identity for [`CopySide`]. Unused slots past `len` inside
/// [`SmallVec`] are default-filled and never read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HoverCell(Side, CompactDiffKey);

impl Default for HoverCell {
    fn default() -> Self {
        Self(Side::New, CompactDiffKey::edit(0))
    }
}

/// The side a text selection copies: the side of the code the pointer is over, held to the one
/// it started on while cells on both sides are entered at once (a press keeps its cell entered
/// as the pointer drags across). Leaving cells doesn't change the side; entering a cell on the
/// other side once every entered cell is there does.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum CopySide {
    Idle(Side),
    /// The cells whose code the pointer is over now (never empty), and the side they copy.
    Hovering { cells: SmallVec<HoverCell, 4>, side: Side },
}

impl Default for CopySide {
    fn default() -> Self { CopySide::Idle(Side::New) }
}

impl CopySide {
    pub(super) fn side(&self) -> Side {
        match self {
            CopySide::Idle(side) | CopySide::Hovering { side, .. } => *side,
        }
    }
    /// The pointer entered (`inside`) the text of the line on `side`, keyed `cell`; returns
    /// whether that changed the side a selection copies. When `hold` is true (a text selection is
    /// active), entered cells are still tracked while the copied side stays fixed.
    pub(super) fn step(&mut self, side: Side, cell: CompactDiffKey, inside: bool, hold: bool) -> bool {
        let was = self.side();
        let entry = HoverCell(side, cell);
        let current = std::mem::replace(&mut *self, CopySide::Idle(side));
        *self = match (current, inside) {
            (CopySide::Idle(copy), true) => {
                let mut cells = SmallVec::new();
                cells.push(entry);
                CopySide::Hovering { cells, side: if hold { copy } else { side } }
            }
            (CopySide::Hovering { mut cells, side: copy }, true) => {
                if !cells.contains(&entry) {
                    cells.push(entry);
                }
                let copy = if !hold && cells.iter().all(|c| c.0 == side) { side } else { copy };
                CopySide::Hovering { cells, side: copy }
            }
            (CopySide::Hovering { mut cells, side: copy }, false) => {
                cells.retain(|c| *c != entry);
                if cells.is_empty() { CopySide::Idle(copy) } else { CopySide::Hovering { cells, side: copy } }
            }
            (idle @ CopySide::Idle(_), false) => idle,
        };
        self.side() != was
    }

    /// A primary press started on a line's code on `side`; switches the copied side there and
    /// returns whether it changed.
    pub(super) fn press(&mut self, side: Side) -> bool {
        let was = self.side();
        match self {
            CopySide::Idle(cur) | CopySide::Hovering { side: cur, .. } => *cur = side,
        }
        self.side() != was
    }
}
