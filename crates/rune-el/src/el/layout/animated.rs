//! Declarative layout-driven animated width and height builders (`El::animated_width`,
//! `El::animated_height`, and `El::animated_height_auto`).

use super::*;

#[inline]
fn target_preserving_anim(anim: impl Into<Anim>) -> Anim {
    let mut out = anim.into();
    if matches!(out.curve, rune_motion::Curve::Decay(_)) {
        out.curve = rune_motion::Curve::Instant;
    }
    out
}

impl El {
    /// Declaratively animate this element's laid-out width in logical points toward `value` along
    /// `anim` (any [`Anim`], [`Spring`], or [`Curve`](rune_motion::Curve)) without storing a
    /// [`Live<f32>`](crate::Live) handle in app state.
    ///
    /// Backed by the same in-place relayout path as [`live_width`](Self::live_width): siblings
    /// reflow, wrapped text re-breaks incrementally, `stick_bottom` scrollports stay pinned,
    /// mid-flight changes inherit position and velocity, and subsequent animation frames run with
    /// zero extra `view()` commits. Lands immediately on mount, [`Tx::instant`](crate::Tx::instant),
    /// [`Tx::settle`](crate::Tx::settle), [`Spring::NONE`], [`Anim::INSTANT`], zero/non-finite
    /// durations, and Reduce Motion. Non-converging [`Curve::Decay`](rune_motion::Curve::Decay)
    /// normalizes to [`Curve::Instant`](rune_motion::Curve::Instant) so layout always reaches the
    /// requested target. Finite values clamp to `0.0..=1_000_000.0` (`-0.0` becomes
    /// `+0.0`); non-finite values (`NaN`, `±inf`) are ignored, preserving the previous valid
    /// width. Pair with [`clip_soft`](Self::clip_soft) or [`clip_x`](Self::clip_x) when shrinking
    /// below child content width.
    pub fn animated_width(mut self, value: f32, anim: impl Into<Anim>) -> Self {
        self.bind_live(crate::live::Bound::declarative_f32(
            value,
            target_preserving_anim(anim),
            crate::live::Property::Width,
        ));
        self
    }

    /// Declaratively animate this element's laid-out height in logical points toward `value` along
    /// `anim` without storing a [`Live<f32>`](crate::Live) handle in app state.
    ///
    /// See [`animated_width`](Self::animated_width) for reflow, snapping, and sanitization
    /// semantics.
    pub fn animated_height(mut self, value: f32, anim: impl Into<Anim>) -> Self {
        self.bind_live(crate::live::Bound::declarative_f32(
            value,
            target_preserving_anim(anim),
            crate::live::Property::Height,
        ));
        self
    }

    /// Declaratively animate this element's laid-out height between `0` (`open == false`) and its
    /// intrinsic `auto` content height (`open == true`) along `anim`, including outside
    /// [`growth`](Self::growth) stacks.
    ///
    /// Automatically clips overflowing children while collapsed or animating, restores `auto`
    /// height and clears the temporary clip once settled open (so later intrinsic content growth
    /// takes effect without being frozen), and supports mid-flight reversal. Lands immediately on
    /// mount, [`Tx::instant`](crate::Tx::instant), [`Tx::settle`](crate::Tx::settle),
    /// [`Spring::NONE`], [`Anim::INSTANT`], zero/non-finite durations, and Reduce Motion.
    /// Non-converging [`Curve::Decay`](rune_motion::Curve::Decay) normalizes to
    /// [`Curve::Instant`](rune_motion::Curve::Instant) so the target height is always reached.
    pub fn animated_height_auto(mut self, open: bool, anim: impl Into<Anim>) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.bind_live(crate::live::Bound::declarative_auto(
            open,
            target_preserving_anim(anim),
            crate::live::Property::Height,
        ));
        self
    }
}
