use rune_motion::{Curve, Spring};

/// How a keyed scroll request anchors its target within the viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ScrollKeyAnchor {
    None,
    /// Place the target's top `y` points below the vertical viewport's top (`Tx::scroll_key_to`).
    Top,
    /// Restore a captured [`crate::ScrollAnchor`] (`Tx::scroll_to_anchor`): vertical on Y, and
    /// horizontal `VirtualList` (`El::virtual_cols`) items on X.
    Anchor,
    /// Place the target's vertical midpoint (for a `TextHighlight`, its inline font-metric box
    /// `[baseline - ascent, baseline + descent]`) `y` points below the viewport's top, snapped to
    /// whole device pixels (`Tx::scroll_key_center_at`).
    CenterSnapped,
}

/// A request to move a viewport to an offset on one axis or both.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct ScrollRequest {
    pub key: String,
    pub x: Option<f64>,
    pub y: Option<f64>,
    /// When true, `x`/`y` are signed deltas applied from each axis's current target.
    pub relative: bool,
    /// The curve it glides on, or None to jump.
    pub glide: Option<Curve>,
    pub anchor: ScrollKeyAnchor,
    pub source: crate::ScrollSource,
    /// True for hand-driven glides (`Tx::scroll_to_with_hand` or `ScrollGlide::hand(true)`):
    /// releases hover hold, cancels any held press in the scrolled viewport, and reports
    /// `ScrollSource::Direct` / `by_hand`.
    pub hand: bool,
    /// Whether distant offset glides clamp the starting offset to within `GLIDE_REACH` viewports
    /// of the target before starting the spring (`true` by default).
    pub pre_jump: bool,
}

impl ScrollRequest {
    /// A request to move the viewport keyed `key` to `(x, y)` points in, at once and from an
    /// app: no glide, no anchor and not by hand.
    #[doc(hidden)] pub fn to(key: impl Into<String>, x: Option<f64>, y: Option<f64>) -> Self {
        Self {
            key: key.into(),
            x,
            y,
            relative: false,
            glide: None,
            anchor: ScrollKeyAnchor::None,
            source: crate::ScrollSource::Programmatic,
            hand: false,
            pre_jump: true,
        }
    }

    /// The same request gliding on `spring` instead of jumping.
    #[doc(hidden)] pub fn glide(mut self, spring: Spring) -> Self {
        self.glide = Some(Curve::Spring(spring));
        self
    }

    /// The same request gliding on `curve` instead of jumping.
    #[doc(hidden)] pub fn glide_curve(mut self, curve: Curve) -> Self {
        self.glide = Some(curve);
        self
    }

    /// Whether distant offset glides first cut to within `GLIDE_REACH` viewports of the target.
    #[doc(hidden)] pub fn pre_jump(mut self, on: bool) -> Self {
        self.pre_jump = on;
        self
    }

    /// The same request reported as `source`.
    #[doc(hidden)] pub fn source(mut self, source: crate::ScrollSource) -> Self {
        self.source = source;
        self
    }

    /// A hand-driven request: releases the hover hold and cancels any held press in the viewport
    /// it scrolls, as the wheel does.
    #[doc(hidden)] pub fn by_hand(mut self) -> Self {
        self.hand = true;
        self
    }

    /// A relative instant scroll by `(dx, dy)` points from each axis's current target.
    #[doc(hidden)] pub fn by(key: impl Into<String>, dx: Option<f64>, dy: Option<f64>) -> Self {
        Self { relative: true, ..Self::to(key, dx, dy) }
    }

    /// A request placing an element at `at` points below the viewport's top rather than moving
    /// to an offset (`Tx::scroll_key_to`, `Tx::scroll_key_center_at`).
    #[doc(hidden)] pub fn anchored(key: impl Into<String>, at: f64, anchor: ScrollKeyAnchor) -> Self {
        Self { anchor, ..Self::to(key, None, Some(at)) }
    }
}
