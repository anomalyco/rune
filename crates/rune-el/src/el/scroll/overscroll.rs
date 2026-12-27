//! Per-viewport overscroll behavior ([`OverscrollBehavior`]) and [`El`] builders:
//! [`El::overscroll_behavior`], [`El::overscroll_behavior_x`], [`El::overscroll_behavior_y`],
//! [`El::always_bounce`], [`El::always_bounce_x`], and [`El::always_bounce_y`].

use super::ScrollEdges;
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
        /// Allows touch drags to rubber-band past the viewport's ends on both axes even when the
        /// content fits inside the viewport (`max == 0.0`), mirroring UIKit's
        /// `alwaysBounceVertical` / `alwaysBounceHorizontal`. Defaults to `false`.
        ///
        /// Keeps the scroll range at `0.0` (no scrollbar is shown), emits [`crate::ScrollSource::Direct`]
        /// to [`El::on_scroll_offset`] while pulled (for pull-to-refresh on short or empty lists),
        /// honors [`OverscrollBehavior::None`] (which suppresses rubber-banding) and Reduce Motion
        /// (snapping flush to `0.0` on release), and leaves mouse-wheel bubbling to outer scrollers
        /// unchanged. Use [`El::always_bounce_y`] or [`El::always_bounce_x`] for a single axis.
        ///
        /// ```
        /// # use rune::{ScrollSpec, col};
        /// let feed = col().scroll(ScrollSpec::default()).always_bounce(true);
        /// # drop(feed);
        /// ```
        [fn(e)] always_bounce / set_always_bounce(on: bool) => {
            let cur = e.cold.scroll_edges.always_bounce;
            let next = (cur & !ScrollEdges::ALWAYS_BOUNCE_BOTH)
                | if on { ScrollEdges::ALWAYS_BOUNCE_BOTH } else { 0 };
            if cur != next {
                e.cold_mut().scroll_edges.always_bounce = next;
            }
        };
        /// Allows touch drags to rubber-band vertically on a scroll viewport ([`El::scroll`] or
        /// [`El::scroll_xy`]) even when its content fits vertically (`max == 0.0`). Defaults to
        /// `false`.
        ///
        /// Honors [`OverscrollBehavior::None`] on the vertical axis and Reduce Motion, and leaves
        /// mouse-wheel bubbling to outer scrollers unchanged.
        [fn(e)] always_bounce_y / set_always_bounce_y(on: bool) => {
            let cur = e.cold.scroll_edges.always_bounce;
            let next = if on {
                cur | ScrollEdges::ALWAYS_BOUNCE_Y
            } else {
                cur & !ScrollEdges::ALWAYS_BOUNCE_Y
            };
            if cur != next {
                e.cold_mut().scroll_edges.always_bounce = next;
            }
        };
        /// Allows touch drags to rubber-band horizontally on a scroll viewport ([`El::scroll_x`] or
        /// [`El::scroll_xy`]) even when its content fits horizontally (`max == 0.0`). Defaults to
        /// `false`.
        ///
        /// Honors [`OverscrollBehavior::None`] on the horizontal axis and Reduce Motion, and leaves
        /// mouse-wheel bubbling to outer scrollers unchanged.
        [fn(e)] always_bounce_x / set_always_bounce_x(on: bool) => {
            let cur = e.cold.scroll_edges.always_bounce;
            let next = if on {
                cur | ScrollEdges::ALWAYS_BOUNCE_X
            } else {
                cur & !ScrollEdges::ALWAYS_BOUNCE_X
            };
            if cur != next {
                e.cold_mut().scroll_edges.always_bounce = next;
            }
        };
        /// Keeps direct touch-scroll deceleration coast, elastic edge rebound, and touch
        /// scroll-snap flings active when Reduce Motion is enabled, matching `UIScrollView` and
        /// mirroring [`crate::ScrollFling::keep_under_reduced_motion`]. Defaults to `false` so
        /// touch scrolling stops and snaps to the edge on release under Reduce Motion.
        ///
        /// Applies only to direct touch gestures on this viewport; decorative animations,
        /// transitions, and programmatic scrolls remain instant under Reduce Motion.
        [fn(e)] scroll_keep_under_reduced_motion / set_scroll_keep_under_reduced_motion(on: bool) => {
            let cur = e.cold.scroll_edges.always_bounce;
            let next = if on {
                cur | ScrollEdges::KEEP_UNDER_REDUCED_MOTION
            } else {
                cur & !ScrollEdges::KEEP_UNDER_REDUCED_MOTION
            };
            if cur != next {
                e.cold_mut().scroll_edges.always_bounce = next;
            }
        };
    }
}
