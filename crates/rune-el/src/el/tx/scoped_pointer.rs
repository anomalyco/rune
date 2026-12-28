//! Synthetic pointer delivery scoped to one element subtree (`Tx::point_in`, `Tx::press_in`,
//! `Tx::drag_in`), leaving the user's real pointer, hover, cursor, focus, and selection alone.

use std::rc::Rc;

use super::Tx;

/// One synthetic pointer gesture queued by [`Tx::point_in`], [`Tx::press_in`], or
/// [`Tx::drag_in`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub enum ScopedPointer {
    Point { within: String, at: [f32; 2], tag: Option<Rc<str>> },
    Press { within: String, at: [f32; 2], tag: Option<Rc<str>> },
    Drag { within: String, from: [f32; 2], to: [f32; 2], tag: Option<Rc<str>> },
}

impl Tx {
    /// Tag synthetic input queued with [`Tx::point_in`], [`Tx::press_in`], or [`Tx::drag_in`] from
    /// now on in this handler.
    ///
    /// Each queued request keeps the tag active when it is called, so multiple senders can tag
    /// separate gestures in the same frame. Pass `None` to clear the outgoing tag for later calls.
    /// Calling this does not change [`Tx::input_tag`] for the currently running handler and does
    /// not carry over into other handlers.
    pub fn set_input_tag(&mut self, tag: Option<Rc<str>>) {
        match tag {
            Some(tag) => self.cold_mut().outgoing_input_tag = Some(tag),
            None => {
                if let Some(cold) = self.cold.as_deref_mut() {
                    cold.outgoing_input_tag = None;
                }
            }
        }
    }

    /// The tag of the synthetic input this handler is running for, set with [`Tx::set_input_tag`].
    ///
    /// Returns `None` for the user's own input and for untagged synthetic input.
    #[inline]
    pub fn input_tag(&self) -> Option<&str> {
        self.cold().and_then(|cold| cold.input_tag.as_deref())
    }

    /// Move a synthetic pointer to window point `at` inside `within` (a key or key path) with no
    /// button down, running `on_pointer_move` on matching descendants under `at`.
    ///
    /// Runs after the current handler against the last built frame. Elements outside `within` are
    /// ignored and cannot occlude it. The user's real pointer position, hover looks, cursor,
    /// keyboard focus, and text selection are unchanged. A missing key or miss is a quiet no-op.
    pub fn point_in(&mut self, within: impl Into<String>, at: [f32; 2]) {
        let cold = self.cold_mut();
        let tag = cold.outgoing_input_tag.clone();
        cold.scoped_pointers.push(ScopedPointer::Point { within: within.into(), at, tag });
    }

    /// Deliver a synthetic primary press (click) at window point `at` inside `within` (a key or
    /// key path), without moving the user's real pointer, hover looks, cursor, focus, or selection.
    ///
    /// First moves the scoped pointer to `at` as [`Tx::point_in`] does (even when nothing handles
    /// presses). Only `within` and its non-inert descendants are hit-tested; elements outside
    /// `within` (including overlays) hear nothing and do not block it. A non-disabled target's
    /// `on_drag` receives `Down` and `Up` before `on_press`. Native dialogs, menus, and URLs are
    /// suppressed. A missing key or miss is a quiet no-op.
    pub fn press_in(&mut self, within: impl Into<String>, at: [f32; 2]) {
        let cold = self.cold_mut();
        let tag = cold.outgoing_input_tag.clone();
        cold.scoped_pointers.push(ScopedPointer::Press { within: within.into(), at, tag });
    }

    /// Deliver a synthetic primary drag from window point `from` to `to` inside `within` (a key or
    /// key path), without moving the user's real pointer, hover looks, cursor, focus, or selection.
    ///
    /// Moves the scoped pointer to `from` (`pressing: false`), to `to` (`pressing: true`), and
    /// releases at `to` (`pressing: false`), interleaving `Down`, `Move`, and `Up` on the topmost
    /// non-disabled, non-inert `on_drag` target at `from` if any. Elements outside `within` are
    /// ignored; native dialogs, menus, and URLs are suppressed. A missing key or miss is a no-op.
    pub fn drag_in(&mut self, within: impl Into<String>, from: [f32; 2], to: [f32; 2]) {
        let cold = self.cold_mut();
        let tag = cold.outgoing_input_tag.clone();
        cold.scoped_pointers.push(ScopedPointer::Drag { within: within.into(), from, to, tag });
    }
}
