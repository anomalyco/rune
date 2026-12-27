//! Pointer-movement guard that suppresses spurious row hover changes while rows scroll or relayout
//! under a stationary pointer.

use std::cell::Cell;
use std::rc::Rc;

use rune::PointerEvent;

/// Suppresses row hover callbacks when scroll or layout moves rows under a stationary pointer,
/// and optionally tracks the currently reported hovered row across rebuilds so non-selectable rows
/// do not emit redundant `None` clears when nothing is hovered.
///
/// Cloning a `HoverGate` shares its underlying cells across a viewport and all of its row
/// handlers.
#[derive(Clone, Debug, Default)]
pub struct HoverGate {
    moved: Rc<Cell<bool>>,
    last_pos: Rc<Cell<Option<(f32, f32)>>>,
    hovered: Rc<Cell<Option<usize>>>,
}

impl HoverGate {
    /// Creates a new idle hover gate with no recorded pointer position or hovered row.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the shared hovered-row cell (for persisting the hovered row across view rebuilds)
    /// and returns `self`.
    pub fn with_hovered_slot(mut self, slot: Rc<Cell<Option<usize>>>) -> Self {
        self.hovered = slot;
        self
    }

    /// Replaces the shared hovered-row cell in place.
    pub fn set_hovered_slot(&mut self, slot: Rc<Cell<Option<usize>>>) {
        self.hovered = slot;
    }

    /// Records a pointer move using `p`'s window-space coordinates, arming the gate only when the
    /// pointer actually moved to a new finite position.
    pub fn record_move(&self, p: PointerEvent) {
        self.record_pos(p.window_x, p.window_y);
    }

    /// Records a window-space pointer position `(x, y)`, arming the gate only when the position is
    /// finite and differs from the previously recorded position.
    pub fn record_pos(&self, x: f32, y: f32) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let pos = (x, y);
        if self.last_pos.replace(Some(pos)) != Some(pos) {
            self.moved.set(true);
        }
    }

    /// Disarms the gate on scroll so rows sliding under a still pointer do not steal highlight.
    pub fn on_scroll(&self) {
        self.moved.set(false);
    }

    /// Clears the armed movement flag, last recorded pointer position, and tracked hovered row
    /// (typically when the pointer leaves the viewport).
    pub fn clear(&self) {
        self.moved.set(false);
        self.last_pos.set(None);
        self.hovered.set(None);
    }

    /// Consumes and returns whether the pointer has moved since the last [`Self::take`],
    /// [`Self::on_scroll`], or [`Self::clear`].
    pub fn take(&self) -> bool {
        self.moved.replace(false)
    }

    /// Returns whether the gate is currently armed without consuming it.
    pub fn has_moved(&self) -> bool {
        self.moved.get()
    }

    /// Returns the last recorded finite window-space pointer position, if any.
    pub fn last_pos(&self) -> Option<(f32, f32)> {
        self.last_pos.get()
    }

    /// Returns the currently tracked hovered row index, if any.
    pub fn hovered(&self) -> Option<usize> {
        self.hovered.get()
    }

    /// Sets the currently tracked hovered row index.
    pub fn set_hovered(&self, index: Option<usize>) {
        self.hovered.set(index);
    }

    /// Replaces the currently tracked hovered row index and returns the previous value.
    pub fn replace_hovered(&self, index: Option<usize>) -> Option<usize> {
        self.hovered.replace(index)
    }
}
