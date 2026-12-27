//! Synthetic pointer delivery scoped to one element subtree (`Tx::point_in`, `Tx::press_in`,
//! `Tx::drag_in`), leaving the user's real pointer, hover, cursor, focus, and selection alone.

use super::Tx;

/// One synthetic pointer gesture queued by [`Tx::point_in`], [`Tx::press_in`], or
/// [`Tx::drag_in`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub enum ScopedPointer {
    Point { within: String, at: [f32; 2] },
    Press { within: String, at: [f32; 2] },
    Drag { within: String, from: [f32; 2], to: [f32; 2] },
}

impl Tx {
    /// Move a synthetic pointer to window point `at` inside `within` (a key or key path) with no
    /// button down, running `on_pointer_move` on matching descendants under `at`.
    ///
    /// Runs after the current handler against the last built frame. Elements outside `within` are
    /// ignored and cannot occlude it. The user's real pointer position, hover looks, cursor,
    /// keyboard focus, and text selection are unchanged. A missing key or miss is a quiet no-op.
    pub fn point_in(&mut self, within: impl Into<String>, at: [f32; 2]) {
        self.cold_mut().scoped_pointers.push(ScopedPointer::Point { within: within.into(), at });
    }

    /// Deliver a synthetic primary press (click) at window point `at` inside `within` (a key or
    /// key path), without moving the user's real pointer, hover looks, cursor, focus, or selection.
    ///
    /// Only `within` and its non-disabled, non-inert descendants are hit-tested; elements outside
    /// `within` (including overlays drawn over it) hear nothing and do not block it. If the topmost
    /// target also has an `on_drag` handler, it receives `Down` and `Up` in place before
    /// `on_press`. Native dialogs, menus, and URLs requested by the synthetic handler are
    /// suppressed. A missing key or miss is a quiet no-op.
    pub fn press_in(&mut self, within: impl Into<String>, at: [f32; 2]) {
        self.cold_mut().scoped_pointers.push(ScopedPointer::Press { within: within.into(), at });
    }

    /// Deliver a synthetic primary drag from window point `from` to `to` inside `within` (a key or
    /// key path), without moving the user's real pointer, hover looks, cursor, focus, or selection.
    ///
    /// Sends `Down` at `from`, `Move` at `to`, and `Up` at `to` to the topmost non-disabled,
    /// non-inert descendant with an `on_drag` handler at `from`. Elements outside `within` hear
    /// nothing and do not block it, and native dialogs, menus, and URLs requested by the synthetic
    /// handler are suppressed. A missing key or miss is a quiet no-op.
    pub fn drag_in(&mut self, within: impl Into<String>, from: [f32; 2], to: [f32; 2]) {
        self.cold_mut().scoped_pointers.push(ScopedPointer::Drag { within: within.into(), from, to });
    }
}
