//! Local pointer event types passed to pointer and press handlers.

#[cfg(doc)]
use super::{Drag, El, Tx};

/// A press position in window points, suitable for a context-menu anchor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerPress {
    pub x: f32,
    pub y: f32,
}

/// Where the pointer is, for [`El::on_pointer_move_local`],
/// [`El::on_secondary_press_local`], [`El::on_any_press`], [`El::on_drop_move`],
/// [`Tx::press_point`] and [`Tx::drop_point`]: `x`, `y`, `w` and `h` in the element's own
/// layout points, as [`Drag`] gives them (`x` and `y` from its top-left as drawn, divided by
/// any scale it draws at, so they hold on a zoomed canvas, and `w` and `h` as its laid-out
/// size in the same units), the same point in window points for a context menu's anchor, and
/// whether any mouse button is currently held down.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PointerEvent {
    pub x: f32,
    pub y: f32,
    /// The element's width in its own layout points (same units as `x`, matching [`Drag::w`]).
    pub w: f32,
    /// The element's height in its own layout points (same units as `y`, matching [`Drag::h`]).
    pub h: f32,
    pub window_x: f32,
    pub window_y: f32,
    /// Whether any mouse button is currently held down anywhere in the window (cleared on
    /// release and [`crate::Runtime::cancel_pointer`], including when the element under
    /// button-down was removed before release).
    pub pressing: bool,
    /// Whether this event originated from touch input.
    pub(crate) touch: bool,
}

impl PointerEvent {
    /// The point in window points, as `on_pointer_move` and `on_secondary_press` give it: a
    /// popup or context menu's anchor.
    pub fn window(&self) -> PointerPress {
        PointerPress { x: self.window_x, y: self.window_y }
    }

    /// Whether this event originated from touch input (a finger tap, drag, or long press).
    /// Returns `false` for mouse moves and clicks, keyboard or accessibility context menus,
    /// and OS file drags.
    pub fn touch(&self) -> bool {
        self.touch
    }

    #[inline]
    pub(crate) fn with_touch(mut self, touch: bool) -> Self {
        self.touch = touch;
        self
    }
}
