//! Per-viewport overscroll behavior ([`OverscrollBehavior`]) and [`El`] builders:
//! [`El::overscroll_behavior`], [`El::overscroll_behavior_x`], and [`El::overscroll_behavior_y`].

use super::super::El;
use super::super::layout::el_setter_pairs;

/// How a scroll viewport handles scroll deltas and elastic rubber-banding past its ends on an
/// axis (mirroring CSS `overscroll-behavior`, `overscroll-behavior-x`, and `overscroll-behavior-y`).
///
/// Set on a scroll viewport ([`El::scroll`], [`El::scroll_x`], or [`El::scroll_xy`]) with
/// [`El::overscroll_behavior`], [`El::overscroll_behavior_x`], or [`El::overscroll_behavior_y`].
/// Defaults to [`OverscrollBehavior::Auto`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OverscrollBehavior {
    /// Default browser-like behavior: reaching a viewport's end chains subsequent wheel or
    /// trackpad deltas to enclosing scroll viewports on that axis, and local elastic
    /// rubber-banding follows the window setting.
    #[default]
    Auto,
    /// Stops scroll chaining to enclosing scroll viewports on this axis once the viewport reaches
    /// its end, while still allowing local elastic rubber-banding when enabled on the window.
    Contain,
    /// Stops both scroll chaining to enclosing scroll viewports and local elastic rubber-banding
    /// on this axis: direct drags and momentum coasting clamp flush at the viewport's bounds.
    None,
}

impl OverscrollBehavior {
    /// Whether this behavior prevents scroll deltas from chaining past the viewport to enclosing
    /// scroll viewports (`Contain` or `None`).
    #[inline]
    pub const fn stops_chaining(self) -> bool {
        !matches!(self, Self::Auto)
    }

    /// Whether this behavior permits local elastic rubber-banding past the viewport's ends
    /// (`Auto` or `Contain`).
    #[inline]
    pub const fn allows_rubber_band(self) -> bool {
        !matches!(self, Self::None)
    }
}

impl El {
    el_setter_pairs! {
        /// Sets [`OverscrollBehavior`] on both axes of a scroll viewport ([`El::scroll`],
        /// [`El::scroll_x`], or [`El::scroll_xy`]), mirroring CSS `overscroll-behavior`.
        ///
        /// - [`OverscrollBehavior::Auto`] (default): chains to enclosing scroll viewports at the
        ///   ends and inherits the window's rubber-band setting.
        /// - [`OverscrollBehavior::Contain`]: stops scroll chaining to enclosing viewports on both
        ///   axes while still permitting local rubber-banding when enabled.
        /// - [`OverscrollBehavior::None`]: stops both scroll chaining and local rubber-banding on
        ///   both axes.
        ///
        /// On a non-scroll element this setting has no effect. Use [`El::overscroll_behavior_x`]
        /// or [`El::overscroll_behavior_y`] to configure one axis independently.
        ///
        /// ```
        /// # use rune::{OverscrollBehavior, ScrollSpec, col};
        /// let menu = col()
        ///     .scroll(ScrollSpec::default())
        ///     .overscroll_behavior(OverscrollBehavior::Contain);
        /// # drop(menu);
        /// ```
        [fn(e)] overscroll_behavior / set_overscroll_behavior(behavior: OverscrollBehavior) => {
            if e.cold.scroll_edges.overscroll_x != behavior
                || e.cold.scroll_edges.overscroll_y != behavior
            {
                let edges = &mut e.cold_mut().scroll_edges;
                edges.overscroll_x = behavior;
                edges.overscroll_y = behavior;
            }
        };
        /// Sets [`OverscrollBehavior`] on the horizontal axis of a scroll viewport
        /// ([`El::scroll_x`] or [`El::scroll_xy`]), mirroring CSS `overscroll-behavior-x`.
        ///
        /// On an [`El::scroll_x`] viewport opted into [`El::scroll_x_wheel`],
        /// [`OverscrollBehavior::Contain`] and [`OverscrollBehavior::None`] also stop remapped
        /// vertical wheel notches from chaining to an enclosing vertical scroll viewport once the
        /// strip reaches its end.
        [fn(e)] overscroll_behavior_x / set_overscroll_behavior_x(behavior: OverscrollBehavior) => {
            if e.cold.scroll_edges.overscroll_x != behavior {
                e.cold_mut().scroll_edges.overscroll_x = behavior;
            }
        };
        /// Sets [`OverscrollBehavior`] on the vertical axis of a scroll viewport
        /// ([`El::scroll`] or [`El::scroll_xy`]), mirroring CSS `overscroll-behavior-y`.
        [fn(e)] overscroll_behavior_y / set_overscroll_behavior_y(behavior: OverscrollBehavior) => {
            if e.cold.scroll_edges.overscroll_y != behavior {
                e.cold_mut().scroll_edges.overscroll_y = behavior;
            }
        };
    }
}
