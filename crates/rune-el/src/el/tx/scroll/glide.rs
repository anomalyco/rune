//! [`ScrollGlide`], [`ScrollAlign`], [`Tx::scroll_key_glide`], and [`Tx::set_key_scroll`].

#[cfg(doc)]
use crate::El;
use crate::Tx;

/// Options for [`Tx::scroll_to_glide`] and [`Tx::scroll_key_glide`].
///
/// Fields are private so options can be added without breaking callers.
/// `ScrollGlide::default()` (and [`ScrollGlide::new`]) matches [`Tx::scroll_to`]: glides on
/// [`crate::tok::motion::GLIDE`], reports [`crate::ScrollSource::Programmatic`], and clamps
/// distant trips to within two viewports of the target before starting the motion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollGlide {
    curve: rune_motion::Curve,
    hand: bool,
    pre_jump: bool,
}

impl Default for ScrollGlide {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollGlide {
    /// Default glide options: [`crate::tok::motion::GLIDE`], programmatic source, and the
    /// two-viewport pre-jump clamp enabled (matching [`Tx::scroll_to`]).
    pub const fn new() -> Self {
        Self {
            curve: rune_motion::Curve::Spring(crate::tok::motion::GLIDE),
            hand: false,
            pre_jump: true,
        }
    }

    /// Glides on `spring` instead of [`crate::tok::motion::GLIDE`] (shorthand for
    /// `self.curve(Curve::Spring(spring))`, matching [`Tx::scroll_to_with`]).
    pub const fn spring(mut self, spring: crate::Spring) -> Self {
        self.curve = rune_motion::Curve::Spring(spring);
        self
    }

    /// Glides on `curve` instead of [`crate::tok::motion::GLIDE`].
    ///
    /// Accepts [`Curve::Tween`](rune_motion::Curve::Tween) for fixed-duration eased scrolls as
    /// well as [`Curve::Spring`](rune_motion::Curve::Spring) and
    /// [`Curve::Instant`](rune_motion::Curve::Instant). A request arriving mid-tween starts a new
    /// tween from the current offset; a request arriving mid-spring keeps the running speed.
    /// Reduced motion, [`Tx::instant`], and settled frames still jump directly to the target.
    pub const fn curve(mut self, curve: rune_motion::Curve) -> Self {
        self.curve = curve;
        self
    }

    /// Treats the glide as hand-driven input when `on` is `true` (matching
    /// [`Tx::scroll_to_with_hand`]): reports [`crate::ScrollSource::Direct`] in
    /// [`El::on_scroll_offset`], releases hover hold mid-glide, dismisses open help tooltips,
    /// and cancels any held press inside the scrolled viewport.
    pub const fn hand(mut self, on: bool) -> Self {
        self.hand = on;
        self
    }

    /// Whether distant targets first cut to within two viewports of the target before starting
    /// the motion (`true` by default, matching [`Tx::scroll_to`]).
    ///
    /// Pass `false` to glide continuously from the currently displayed offset on both axes,
    /// leaving the offset unchanged on `frame(0.0)` and animating from there on subsequent
    /// timed frames. Reduced motion, [`Tx::instant`], and settled frames still jump directly
    /// to the target.
    pub const fn pre_jump(mut self, on: bool) -> Self {
        self.pre_jump = on;
        self
    }

    #[doc(hidden)]
    pub const fn motion_curve(self) -> rune_motion::Curve {
        self.curve
    }

    #[doc(hidden)]
    pub const fn is_hand(self) -> bool {
        self.hand
    }

    #[doc(hidden)]
    pub const fn uses_pre_jump(self) -> bool {
        self.pre_jump
    }
}

/// Where [`Tx::scroll_key_glide`] aligns a keyed element or virtual row inside its vertical
/// scroll viewport.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollAlign {
    /// Place the target's top edge `inset` logical points below the viewport's top edge.
    Start(f32),
    /// Place the target's bottom edge `inset` logical points above the viewport's bottom edge.
    End(f32),
    /// Vertically centre the target inside the viewport.
    Center,
}

impl Tx {
    /// Reveal a keyed element, virtual row, or [`crate::TextHighlight`] and glide it to `align`
    /// inside its vertical scroll viewport using `options` ([`ScrollGlide`]).
    ///
    /// Unmounted virtual rows (including `"row/mark"` descendant paths) are mounted and measured,
    /// and the glide target is rechecked as rows measure or layout moves. Pass
    /// `ScrollGlide::new().curve(Curve::Instant)` (or call [`Tx::instant`]) to jump immediately;
    /// reduced motion and settled frames also jump.
    #[inline]
    pub fn scroll_key_glide(
        &mut self,
        key: impl Into<String>,
        align: ScrollAlign,
        options: ScrollGlide,
    ) {
        self.push_scroll_key_glide(key.into(), align, options);
    }

    #[inline(never)]
    fn push_scroll_key_glide(&mut self, key: String, align: ScrollAlign, options: ScrollGlide) {
        self.cold_mut()
            .scroll_to
            .push(crate::runtime::ScrollReveal::aligned(None, key, align, options));
    }

    /// Sets the default keyboard scrolling and [`Tx::scroll_page`] behavior for this window from
    /// now on, as [`App::key_scroll`](crate::App::key_scroll) configures at launch.
    ///
    /// Individual scroll viewports can still override this with [`El::key_scroll`].
    pub fn set_key_scroll(&mut self, spec: crate::KeyScroll) {
        self.cold_mut().key_scroll = Some(spec);
    }

    /// Sets the default focus-reveal scrolling behavior for this window from now on, as
    /// [`App::focus_reveal`](crate::App::focus_reveal) configures at launch.
    ///
    /// Individual scroll viewports can still override this with [`El::focus_reveal`].
    pub fn set_focus_reveal(&mut self, spec: crate::FocusReveal) {
        self.cold_mut().focus_reveal = Some(spec);
    }
}
