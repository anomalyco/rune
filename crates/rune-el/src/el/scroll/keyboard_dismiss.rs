//! Per-viewport interactive software-keyboard dismissal policy ([`KeyboardDismissMode`]) and
//! [`El::keyboard_dismiss_mode`] / [`El::set_keyboard_dismiss_mode`].

use super::super::El;
use super::super::layout::el_setter_pairs;

/// How a touch scroll drag over a scroll viewport interacts with an open on-screen software
/// keyboard (mirroring UIKit's `UIScrollView.KeyboardDismissMode`).
///
/// Configure on a scroll viewport ([`El::scroll`], [`El::scroll_x`], or [`El::scroll_xy`]) via
/// [`El::keyboard_dismiss_mode`]. Defaults to [`KeyboardDismissMode::None`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum KeyboardDismissMode {
    /// Touch drags over the scroll viewport leave the software keyboard open.
    #[default]
    None,
    /// The software keyboard dismisses as soon as a touch scroll drag begins on the viewport.
    OnDrag,
    /// Dragging a finger downward across the top edge of the software keyboard pulls the keyboard
    /// down interactively with the finger; releasing past the midpoint (or with downward fling
    /// velocity) dismisses it, while releasing above restores it smoothly.
    ///
    /// On hosts that cannot move the system keyboard interactively (such as Android below API 30
    /// and mobile web), this falls back to [`Self::OnDrag`] instead of moving `keyboard_inset`
    /// behind a stationary keyboard.
    Interactive,
}

impl El {
    el_setter_pairs! {
        /// Configures how touch drags on a scroll viewport interact with an open software keyboard
        /// ([`KeyboardDismissMode::None`], [`KeyboardDismissMode::OnDrag`], or
        /// [`KeyboardDismissMode::Interactive`]).
        ///
        /// Defaults to [`KeyboardDismissMode::None`]. Stored in cold scroll metadata so it adds
        /// zero bytes to [`El`] or `Node`. On a non-scroll element this setting has no effect.
        ///
        /// ```
        /// # use rune::{KeyboardDismissMode, ScrollSpec, col};
        /// let feed = col()
        ///     .scroll(ScrollSpec::default())
        ///     .keyboard_dismiss_mode(KeyboardDismissMode::Interactive);
        /// # drop(feed);
        /// ```
        [fn(e)] keyboard_dismiss_mode / set_keyboard_dismiss_mode(mode: KeyboardDismissMode) => {
            if e.cold.scroll_edges.keyboard_dismiss != mode {
                e.cold_mut().scroll_edges.keyboard_dismiss = mode;
            }
        };
    }

    /// The soft-keyboard dismissal policy set by [`El::keyboard_dismiss_mode`].
    #[inline]
    pub fn keyboard_dismiss_mode_value(&self) -> KeyboardDismissMode {
        self.cold.scroll_edges.keyboard_dismiss
    }
}