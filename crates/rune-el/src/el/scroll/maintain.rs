//! Configuration and builders for [`El::maintain_visible_content_position`].

use super::super::El;
use super::ScrollEdges;
use crate::el::layout::el_setter_pairs;

#[inline]
fn clamp_non_neg_finite(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// Configuration for keeping visible content anchored across prepends/appends and optionally
/// following the bottom of a vertical scroll viewport ([`El::maintain_visible_content_position`]).
///
/// - **Anchoring:** Enables viewport scroll anchoring (including prepends while resting at
///   `offset == 0.0`) whenever the viewport is not pinned, scrolling, gliding, or inside its
///   active bottom-follow threshold. [`El::no_scroll_anchor`] still opts out.
/// - **Bottom following:** When [`Self::autoscroll_to_bottom_threshold`] is `Some(points)`, the
///   viewport opens pinned at the bottom (like `ScrollSpec { stick_bottom: true }`) and re-pins
///   whenever content grows or the viewport shrinks while resting within `points` of the previous
///   bottom, still honoring `Tx::release_stick_bottom` and [`El::stick_bottom_stop_at`]. When
///   `None`, the viewport keeps its normal top origin for prepend-only lists.
/// - **Animated catch-up:** When [`Self::animated`] is `true`, discrete jumps larger than
///   [`Self::animate_above`] points (default `120.0`) glide to the bottom on `motion::GLIDE`,
///   while smaller appends (such as streaming tokens) track tightly. Yields to `GrowthSpec` and
///   slack when the viewport wraps a growth stack, and snaps immediately under Reduce Motion or
///   on initial mount.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaintainVisibleContentPosition {
    autoscroll_to_bottom_threshold: Option<f32>,
    animated: bool,
    animate_above: f32,
}

impl MaintainVisibleContentPosition {
    /// Default jump size (in points) above which `animated(true)` glides instead of snapping.
    pub const DEFAULT_ANIMATE_ABOVE: f32 = 120.0;

    /// Creates an anchoring-only configuration (no automatic bottom following).
    #[inline]
    pub const fn new() -> Self {
        Self {
            autoscroll_to_bottom_threshold: None,
            animated: false,
            animate_above: Self::DEFAULT_ANIMATE_ABOVE,
        }
    }

    /// Creates a configuration that opens pinned at the bottom and catches up when resting within
    /// `threshold` points of the previous bottom. Non-finite or negative values clamp to `0.0`.
    #[inline]
    pub fn follow_bottom(threshold: f32) -> Self {
        Self::new().autoscroll_to_bottom_threshold(Some(threshold))
    }

    /// Sets the distance from the bottom (in points) within which growth or viewport shrinks
    /// re-pin and follow the bottom, or `None` for anchoring-only behavior. Non-finite or negative
    /// values clamp to `0.0`.
    #[inline]
    pub fn autoscroll_to_bottom_threshold(mut self, points: Option<f32>) -> Self {
        self.autoscroll_to_bottom_threshold = points.map(clamp_non_neg_finite);
        self
    }

    /// Enables or disables gliding on `motion::GLIDE` for bottom-follow jumps larger than
    /// [`Self::animate_above`] points (default `false`).
    #[inline]
    pub const fn animated(mut self, on: bool) -> Self {
        self.animated = on;
        self
    }

    /// Sets the minimum jump distance (in points) that glides when [`Self::animated`] is `true`
    /// (default [`Self::DEFAULT_ANIMATE_ABOVE`]). Non-finite or negative values clamp to `0.0`.
    #[inline]
    pub fn animate_above(mut self, points: f32) -> Self {
        self.animate_above = clamp_non_neg_finite(points);
        self
    }

    /// Configured autoscroll-to-bottom threshold in points, if enabled.
    #[inline]
    pub const fn threshold(&self) -> Option<f32> {
        self.autoscroll_to_bottom_threshold
    }

    /// Whether large bottom-follow jumps glide instead of snapping.
    #[inline]
    pub const fn is_animated(&self) -> bool {
        self.animated
    }

    /// Jump cutoff in points above which [`Self::is_animated`] triggers a glide.
    #[inline]
    pub const fn animate_above_pts(&self) -> f32 {
        self.animate_above
    }
}

impl Default for MaintainVisibleContentPosition {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl El {
    el_setter_pairs! {
        /// Keeps visible content anchored across prepends (including at `offset == 0.0`) and
        /// appends, and optionally follows the bottom within a configurable threshold with
        /// animated catch-up for large discrete jumps.
        ///
        /// Leaves `ScrollSpec` struct literals unchanged; may be chained before or after
        /// [`El::scroll`] / [`El::scroll_xy`]. See [`MaintainVisibleContentPosition`].
        [fn(e)] maintain_visible_content_position /
        /// [`El::maintain_visible_content_position`] in place.
        set_maintain_visible_content_position(config: MaintainVisibleContentPosition) => {
            let cold = e.cold_mut();
            cold.maintain_visible = Some(config);
            cold.scroll_edges.anchor |= ScrollEdges::ANCHOR_VIEWPORT;
            if config.threshold().is_some()
                && cold.scroll_axes.y()
                && let Some(ref mut sp) = cold.scroll
            {
                sp.stick_bottom = true;
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::el::{ScrollSpec, col};

    #[test]
    fn config_clamps_and_enables_anchor_and_stick_bottom_in_either_order() {
        let cfg = MaintainVisibleContentPosition::follow_bottom(-10.0)
            .animated(true)
            .animate_above(f32::NAN);
        assert_eq!(cfg.threshold(), Some(0.0));
        assert!(cfg.is_animated());
        assert_eq!(cfg.animate_above_pts(), 0.0);

        let after = col()
            .scroll(ScrollSpec { stick_bottom: false })
            .maintain_visible_content_position(MaintainVisibleContentPosition::follow_bottom(64.0));
        assert!(after.cold.scroll_edges.viewport_anchor());
        assert_eq!(after.cold.scroll.map(|s| s.stick_bottom), Some(true));

        let before = col()
            .maintain_visible_content_position(MaintainVisibleContentPosition::follow_bottom(64.0))
            .scroll(ScrollSpec { stick_bottom: false });
        assert!(before.cold.scroll_edges.viewport_anchor());
        assert_eq!(before.cold.scroll.map(|s| s.stick_bottom), Some(true));

        let prepend_only = col()
            .scroll(ScrollSpec { stick_bottom: false })
            .maintain_visible_content_position(MaintainVisibleContentPosition::new());
        assert!(prepend_only.cold.scroll_edges.viewport_anchor());
        assert_eq!(prepend_only.cold.scroll.map(|s| s.stick_bottom), Some(false));
    }
}
