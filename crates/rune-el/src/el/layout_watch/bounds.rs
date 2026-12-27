//! Per-axis layout bounds reported to [`El::on_layout_bounds`], [`El::on_layout_bounds_tx`], and
//! [`El::on_layout_bounds_any`].

use std::rc::Rc;

use crate::states::{States, downcast};
use crate::{El, Tx};

/// How layout constrains an element along one axis, in logical points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LayoutBound {
    /// The axis has a definite, stretched, or grown size (equal to the laid-out extent).
    Fixed(f32),
    /// The axis is sized by its content, up to at most this many points of available room.
    AtMost(f32),
    /// The axis has no upper limit (for example, inside a scrolling viewport on that axis without
    /// an explicit `max_w` / `max_h`).
    Unbounded,
}

/// Per-axis [`LayoutBound`] pair passed to [`El::on_layout_bounds`], [`El::on_layout_bounds_tx`],
/// and [`El::on_layout_bounds_any`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutBounds {
    pub width: LayoutBound,
    pub height: LayoutBound,
}

/// Type-erased callback backing [`El::on_layout_bounds`], [`El::on_layout_bounds_tx`], and
/// [`El::on_layout_bounds_any`].
#[doc(hidden)]
pub type LayoutBoundsFn = Rc<dyn Fn(States<'_>, [f32; 4], LayoutBounds, &mut Tx)>;

impl El {
    #[inline(never)]
    fn set_on_layout_bounds_inner(mut self, f: LayoutBoundsFn) -> Self {
        self.handlers.on_layout_bounds = Some(f);
        self
    }

    /// Like [`El::on_layout`], also reporting how layout bounds each axis ([`LayoutBounds`]).
    ///
    /// Runs once after the first layout, then whenever the laid-out rect moves or resizes by more
    /// than 0.5 pt, the display scale changes, either axis changes [`LayoutBound`] variant, or a
    /// bound's value changes by more than 0.5 pt (even when the element's own rect is unchanged).
    pub fn on_layout_bounds<S: 'static>(
        self,
        f: impl Fn(&mut S, [f32; 4], LayoutBounds) + 'static,
    ) -> Self {
        self.set_on_layout_bounds_inner(Rc::new(move |s, rect, bounds, _| {
            f(downcast::<S>(s), rect, bounds);
        }))
    }

    /// [`El::on_layout_bounds`] with a [`Tx`] (for example to read [`Tx::scale`] or call
    /// [`Tx::live_only`]).
    pub fn on_layout_bounds_tx<S: 'static>(
        self,
        f: impl Fn(&mut S, [f32; 4], LayoutBounds, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_layout_bounds_inner(Rc::new(move |s, rect, bounds, tx| {
            f(downcast::<S>(s), rect, bounds, tx);
        }))
    }

    /// [`El::on_layout_bounds_tx`] for a component that does not read the app's state type.
    pub fn on_layout_bounds_any(
        self,
        f: impl Fn([f32; 4], LayoutBounds, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_layout_bounds_inner(Rc::new(move |_, rect, bounds, tx| {
            f(rect, bounds, tx);
        }))
    }
}
