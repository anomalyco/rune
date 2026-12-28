//! [`ScrollPhase`] and the [`El::on_scroll_end`] settle observers.

use std::rc::Rc;

use super::{ScrollPos, ScrollSource};
use crate::states::{StateAccess, downcast};
use crate::{El, Tx};

/// Current motion or gesture phase of a scroll viewport, reported in [`ScrollPos::phase`].
///
/// When both axes of a `scroll_xy` viewport are active at once, the highest-priority phase wins:
/// [`Tracking`](Self::Tracking) > [`Returning`](Self::Returning) > [`Coasting`](Self::Coasting) >
/// [`Gliding`](Self::Gliding) > [`Rest`](Self::Rest).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollPhase {
    /// No active gesture, coast, edge return, or glide owns the viewport.
    #[default]
    Rest,
    /// A finger, phased trackpad pan, or pointer drag currently holds or moves the viewport.
    Tracking,
    /// Post-release momentum is coasting the viewport inside its bounds.
    Coasting,
    /// Elastic overscroll is returning the viewport from outside `[0, max]` back to an edge.
    Returning,
    /// A programmatic glide, scroll-snap settle glide, or notched mouse-wheel ease is running.
    Gliding,
}

impl ScrollPos {
    #[doc(hidden)]
    pub const fn from_parts(
        offset: [f32; 2],
        max: [f32; 2],
        viewport: [f32; 2],
        drawn: [f32; 2],
        direction: crate::Direction,
        source: ScrollSource,
    ) -> Self {
        Self {
            offset,
            max,
            viewport,
            drawn,
            direction,
            source,
            target: None,
            velocity: [0.0, 0.0],
            phase: ScrollPhase::Rest,
            held: false,
        }
    }
}

impl El {
    #[inline(never)]
    fn set_on_scroll_end_inner(mut self, f: crate::el::ScrollOffsetFn) -> Self {
        self.handlers.on_scroll_end = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_scroll_end_tx_inner(mut self, f: crate::el::ScrollOffsetTxFn) -> Self {
        self.handlers.on_scroll_end_tx = Some(f);
        self
    }

    /// On a scroll viewport: called once with the resting [`ScrollPos`] (`phase ==`
    /// [`ScrollPhase::Rest`], `velocity == [0.0, 0.0]`) when the viewport comes to rest after
    /// scrolling (a drag, fling, edge return, glide, wheel scroll, scroll key, or explicit
    /// `Tx::scroll_*` move).
    ///
    /// Does not fire on initial layout or passive layout shifts (such as `stick_bottom` following
    /// content growth, `scroll_anchor` compensation, or resize clamping). Coexists with
    /// [`El::on_scroll_offset`] and [`El::on_scroll_end_state`].
    pub fn on_scroll_end(self, f: impl Fn(ScrollPos) + 'static) -> Self {
        self.set_on_scroll_end_inner(Rc::new(f))
    }

    /// Stateful counterpart to [`El::on_scroll_end`]: called once with `&mut S`, the resting
    /// [`ScrollPos`], and a [`Tx`] when the viewport comes to rest after scrolling.
    ///
    /// State mutations commit unless the handler calls [`Tx::live_only`].
    pub fn on_scroll_end_state<S: 'static>(
        self,
        f: impl Fn(&mut S, ScrollPos, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_scroll_end_tx_inner(Rc::new(move |s, pos, tx| f(downcast::<S>(s), pos, tx)))
    }

    /// Like [`El::on_scroll_end_state`], delivering the active state via [`StateAccess`] so
    /// non-generic component builders can observe scroll settle without naming `S`.
    pub fn on_scroll_end_handler(
        self,
        f: impl Fn(StateAccess<'_>, ScrollPos, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_scroll_end_tx_inner(Rc::new(move |s, pos, tx| {
            f(StateAccess::new(s), pos, tx)
        }))
    }
}
