//! Dragging a list's rows into a new order.

use crate::grip::Grip;

/// Points the pointer travels before a press on a row becomes a drag.
const SLOP: f32 = 4.0;

fn row_pitch(h: f32, gap: f32) -> f32 {
    let h_clean = if h.is_finite() { h.max(0.0) } else { 0.0 };
    (f64::from(h_clean) + f64::from(gap)).clamp(1.0, f64::from(f32::MAX)) as f32
}

/// How a dragged row's pointer offset chooses its landing slot.
///
/// The default is [`ReorderLanding::Nearest`]. Pass [`ReorderLanding::HalfRow`] to
/// [`Reorder::landing`] for desktop sidebar semantics (GTK, Finder): dragging from a row's middle
/// lands before or after each neighbour according to which half the pointer is in, and into the
/// gap between rows.
///
/// ```
/// # extern crate rune_kit_core as rune_kit;
/// use rune_kit::shell::{Reorder, ReorderLanding};
///
/// let reorder = Reorder::new().gap(2.0).landing(ReorderLanding::HalfRow);
/// assert_eq!(reorder.dragging(), None);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ReorderLanding {
    /// Round `dy / pitch` to the nearest slot (default).
    #[default]
    Nearest,
    /// Truncate `dy / pitch` toward zero, stepping once the pointer crosses each neighbour's
    /// middle from the dragged row's middle.
    HalfRow,
}

/// A list's drag to reorder, owned by the app: `Reorder::new().gap(4.0)`. Pass it to each
/// row's `SidebarRow::reorder` or `SidebarRow::reorder_tx`. Rows are taken to share one height.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reorder {
    grip: Grip<Lift>,
    gap: f32,
    landing: ReorderLanding,
    cancel_x: Option<f32>,
    drag_threshold: Option<f32>,
}

/// A row held by a press: still a press inside the slop, then a drag that carries it from its
/// place `from` to `to` (`None` when outside [`Reorder::cancel_outside_x`], in an empty list, or
/// once `from >= count`), `dy` from where it was pressed, rows `pitch` apart, and the latest list
/// length `count` observed by `follow`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Lift {
    Pressed { index: usize },
    Dragging { from: usize, to: Option<usize>, dy: f32, pitch: f32, count: usize },
}

impl Reorder {
    pub fn new() -> Reorder {
        Reorder::default()
    }
    /// Points between the rows (the list's gap), so a row steps aside by its height plus this.
    /// Negative values clamp to `0.0`; non-finite values are ignored.
    pub fn gap(mut self, points: f32) -> Self {
        if points.is_finite() {
            self.gap = points.max(0.0);
        }
        self
    }
    /// Sets how the dragged row's vertical offset chooses its landing slot (default
    /// [`ReorderLanding::Nearest`]).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::shell::{Reorder, ReorderLanding};
    ///
    /// let reorder = Reorder::new().gap(2.0).landing(ReorderLanding::HalfRow);
    /// assert_eq!(reorder.target(), None);
    /// ```
    pub fn landing(mut self, landing: ReorderLanding) -> Self {
        self.landing = landing;
        self
    }
    /// Cancels the reorder while the pointer is farther than `max_dx` points horizontally from
    /// where the press began (`dx.abs() > max_dx`). While outside the margin, [`Self::target`]
    /// returns `None`, neighbouring rows' [`Self::shift`] returns to `0.0`, and releasing cancels
    /// the drop instead of clamping to an end of the list. Negative values clamp to `0.0`.
    /// By default there is no horizontal cancel margin.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::shell::Reorder;
    ///
    /// let reorder = Reorder::new().gap(2.0).cancel_outside_x(80.0);
    /// assert_eq!(reorder.target(), None);
    /// ```
    pub fn cancel_outside_x(mut self, max_dx: f32) -> Self {
        if max_dx.is_finite() {
            self.cancel_x = Some(max_dx.max(0.0));
        } else if max_dx == f32::INFINITY {
            self.cancel_x = None;
        }
        self
    }
    /// Pointer travel in points before a press on a row becomes a drag (default `4.0`). Negative
    /// and non-finite values clamp to `0.0`.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::shell::Reorder;
    ///
    /// let reorder = Reorder::new().drag_threshold(6.0);
    /// assert_eq!(reorder.dragging(), None);
    /// ```
    pub fn drag_threshold(mut self, points: f32) -> Self {
        self.drag_threshold = Some(if points.is_finite() && points > 0.0 { points } else { 0.0 });
        self
    }
    fn slop(&self) -> f32 {
        self.drag_threshold.unwrap_or(SLOP)
    }
    pub(super) fn click_slop(&self) -> Option<f32> {
        self.drag_threshold
    }
    /// The row being dragged, by its index before the drag.
    pub fn dragging(&self) -> Option<usize> {
        match self.grip.get() {
            Some(Lift::Dragging { from, .. }) => Some(*from),
            _ => None,
        }
    }
    /// Where the dragged row would land if dropped now, or `None` when not dragging, while
    /// outside [`Self::cancel_outside_x`], or once the list shrinks to `from >= count`.
    pub fn target(&self) -> Option<usize> {
        match self.grip.get() {
            Some(Lift::Dragging { to, .. }) => *to,
            _ => None,
        }
    }
    /// The active drag's vertical offset (`dy`) from where the press began, in points, or `None`
    /// when idle or still inside the press slop.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::shell::Reorder;
    ///
    /// let reorder = Reorder::new();
    /// assert_eq!(reorder.offset(), None);
    /// ```
    pub fn offset(&self) -> Option<f32> {
        match self.grip.get() {
            Some(Lift::Dragging { dy, .. }) => Some(*dy),
            _ => None,
        }
    }
    /// The active drag's row pitch (row height plus gap, at least 1 point), or `None` when idle
    /// or still inside the press slop.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::shell::Reorder;
    ///
    /// let reorder = Reorder::new();
    /// assert_eq!(reorder.pitch(), None);
    /// ```
    pub fn pitch(&self) -> Option<f32> {
        match self.grip.get() {
            Some(Lift::Dragging { pitch, .. }) => Some(*pitch),
            _ => None,
        }
    }

    /// Whether a press on a row holds the list (pressed or dragging).
    pub(super) fn held(&self) -> bool {
        self.grip.is_held()
    }

    /// The latest list length observed by `follow` during the active drag, if any.
    pub(super) fn last_count(&self) -> Option<usize> {
        match self.grip.get() {
            Some(Lift::Dragging { count, .. }) => Some(*count),
            _ => None,
        }
    }

    /// The primary button went down on row `index`, at `at` in window points. A drag whose
    /// release was lost ends here, moving nothing.
    pub(super) fn press(&mut self, index: usize, at: [f32; 2]) {
        self.grip.press(Lift::Pressed { index }, Some(at));
    }

    /// The row's own drag moved to `at` in window points, `(dx, dy)` from the press on row
    /// `index`.
    pub(super) fn drag(&mut self, index: usize, count: usize, at: [f32; 2], dx: f32, dy: f32, h: f32) {
        self.grip.moved(at);
        self.follow(index, count, dx, dy, h);
    }

    /// The pointer moved to `at`, seen from any row. Returns whether that showed the drag's
    /// release was lost, so the list let go of its row.
    pub(super) fn pointer(&mut self, at: [f32; 2]) -> bool {
        self.grip.pointer(at).is_some()
    }

    /// The pointer moved `(dx, dy)` since the press on row `index`, which is `h` tall.
    pub(super) fn follow(&mut self, index: usize, count: usize, dx: f32, dy: f32, h: f32) {
        let slop = self.slop();
        let outside = self.cancel_x.is_some_and(|max| !dx.is_finite() || dx.abs() > max);
        let (from, pitch) = match self.grip.get() {
            Some(&Lift::Dragging { from, to, dy: prev_dy, pitch, count: prev_count }) => {
                if !dy.is_finite() {
                    let clamped = if outside || from >= count { None } else { to.map(|t| t.min(count - 1)) };
                    if clamped != to || prev_count != count {
                        self.grip.hold(Lift::Dragging { from, to: clamped, dy: prev_dy, pitch, count });
                    }
                    return;
                }
                (from, pitch)
            }
            Some(&Lift::Pressed { index: from }) if from >= count => {
                self.grip.release();
                return;
            }
            None if index >= count => {
                self.grip.release();
                return;
            }
            _ if !dy.is_finite() || dy.abs() <= slop => return,
            Some(&Lift::Pressed { index }) => (index, row_pitch(h, self.gap)),
            None => (index, row_pitch(h, self.gap)),
        };
        let to = if outside || count == 0 || from >= count {
            None
        } else {
            let steps = match self.landing {
                ReorderLanding::Nearest => (dy / pitch).round(),
                ReorderLanding::HalfRow => (dy / pitch).trunc(),
            };
            Some((from as f32 + steps).clamp(0.0, (count - 1) as f32) as usize)
        };
        self.grip.hold(Lift::Dragging { from, to, dy, pitch, count });
    }

    /// The drag ended: `(from, to)` for a drop that moves a row, `None` for a cancel or a drop
    /// in place.
    pub(super) fn end(&mut self, cancelled: bool) -> Option<(usize, usize)> {
        match self.grip.release()? {
            Lift::Dragging { from, to: Some(to), .. } if !cancelled && from != to => Some((from, to)),
            _ => None,
        }
    }

    /// How far row `index` sits from its resting place, in points: the dragged row follows the
    /// pointer (`dy`), rows between its starting slot and [`Self::target`] step aside by one pitch
    /// toward the gap it left, and all other rows sit at `0.0` (including every neighbour while
    /// outside [`Self::cancel_outside_x`]).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::shell::Reorder;
    ///
    /// let reorder = Reorder::new();
    /// assert_eq!(reorder.shift(0), 0.0);
    /// ```
    pub fn shift(&self, index: usize) -> f32 {
        let Some(&Lift::Dragging { from, to, dy, pitch, .. }) = self.grip.get() else { return 0.0 };
        if index == from {
            dy
        } else if let Some(to) = to {
            if from < index && index <= to {
                -pitch
            } else if to <= index && index < from {
                pitch
            } else {
                0.0
            }
        } else {
            0.0
        }
    }
}

#[cfg(test)]
#[path = "reorder_tests.rs"]
mod tests;
