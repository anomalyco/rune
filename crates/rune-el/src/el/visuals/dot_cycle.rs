//! Single-element grid of rounded dots driven by wall-clock opacity [`Cycle`] curves
//! (`El::dot_cycle`).

use super::*;

/// One rounded-square dot inside a [`DotCycle`], placed in the cycle's square `view` box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DotCycleDot {
    /// Left edge in `view` units.
    pub x: f32,
    /// Top edge in `view` units.
    pub y: f32,
    /// Side length in `view` units.
    pub size: f32,
    /// Corner radius in `view` units.
    pub radius: f32,
    /// Resting opacity when `cycle` is `None`, or reduced motion holds the cycle
    /// ([`DotCycle::essential`] keeps it running).
    pub still: f32,
    /// Repeating wall-clock opacity curve, or `None` for a steady dot.
    pub cycle: Option<Cycle>,
}

/// A single-element grid of rounded dots whose opacities follow wall-clock [`Cycle`] curves
/// ([`El::dot_cycle`](crate::El::dot_cycle)).
///
/// Drawing a dot-grid indicator as one element avoids building a subtree of per-dot elements,
/// lets paint keep reuse unchanged sibling rows cleanly, and allows platforms with native layer
/// animation (Core Animation on macOS) to composite eligible indicators without waking the app
/// render loop.
///
/// ```
/// use rune::{Color, Cycle, DotCycle, DotCycleDot, el};
///
/// const DOTS: &[DotCycleDot] = &[DotCycleDot {
///     x: 6.0,
///     y: 6.0,
///     size: 4.0,
///     radius: 1.0,
///     still: 0.6,
///     cycle: None,
/// }];
/// let spinner = el()
///     .size(16.0, 16.0)
///     .dot_cycle(DotCycle { view: 16.0, color: Color::WHITE, fps: 30.0, dots: DOTS, essential: false });
/// # let _ = spinner;
/// ```
#[derive(Clone, Copy, Debug)]
pub struct DotCycle {
    /// Side length of the square local coordinate box (`> 0.0`).
    pub view: f32,
    /// Base dot ink colour before each dot's sampled opacity is applied.
    pub color: Color,
    /// Sample rate in Hz when Rune paints the dots on the GPU (`Cycle::DISPLAY_RATE` for display
    /// rate; positive finite values clamp to `>= 1.0` Hz via [`rune_motion::AnimRate::from_fps`]).
    pub fps: f32,
    /// Dots in paint order.
    pub dots: &'static [DotCycleDot],
    /// Keeps the dots cycling under reduced motion ([`Self::essential`]); `false` holds each
    /// dot at its `still` opacity.
    pub essential: bool,
}

impl PartialEq for DotCycle {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.view == other.view
            && self.color == other.color
            && self.fps == other.fps
            && self.essential == other.essential
            && (std::ptr::eq(self.dots, other.dots) || self.dots == other.dots)
    }
}

impl DotCycle {
    /// Keeps the dots cycling, at their own rate, while the window reduces motion. For an
    /// indicator of ongoing work (a spinner), which reads as stalled when it holds still; the
    /// default `false` holds each dot at its `still` opacity.
    ///
    /// ```
    /// use rune::{Color, DotCycle};
    ///
    /// let spec = DotCycle { view: 16.0, color: Color::WHITE, fps: 30.0, dots: &[], essential: false };
    /// assert!(spec.essential(true).essential);
    /// ```
    #[inline]
    #[must_use]
    pub const fn essential(mut self, on: bool) -> Self {
        self.essential = on;
        self
    }

    /// Whether reduced motion holds the dots at their `still` opacities: `reduced_motion` is on
    /// and the cycle isn't [`Self::essential`]. The one test paint, wakes, loop-only steps and
    /// the native offload use.
    #[inline]
    #[doc(hidden)] pub const fn held(&self, reduced_motion: bool) -> bool {
        reduced_motion && !self.essential
    }

    /// Whether any dot carries an animated opacity [`Cycle`].
    #[inline]
    #[doc(hidden)] pub fn has_animated_dots(&self) -> bool {
        self.dots.iter().any(|d| d.cycle.is_some())
    }

    /// Normalized GPU sample rate in Hz (`0.0` = display rate, else `>= 1.0` Hz).
    #[inline]
    #[doc(hidden)] pub fn effective_fps(&self) -> f32 {
        rune_motion::AnimRate::from_fps(self.fps).fps()
    }

    /// Timer wake interval in seconds for stepped GPU sampling, or `None` at display rate.
    #[inline]
    #[doc(hidden)] pub fn frame_interval(&self) -> Option<f64> {
        let fps = self.effective_fps();
        (fps != Cycle::DISPLAY_RATE).then(|| 1.0 / f64::from(fps))
    }

    /// Quantizes `clock` to this dot cycle's configured GPU sample rate (`self.fps`), or returns
    /// `clock` unmodified when sampling at [`Cycle::DISPLAY_RATE`] (`0.0`, negative, or non-finite).
    #[inline]
    pub fn sample_clock(&self, clock: f64) -> f64 {
        if !clock.is_finite() {
            return clock;
        }
        let rate = rune_motion::AnimRate::from_fps(self.fps);
        if rate.is_display_rate() {
            clock
        } else {
            let (hz, eps) = (f64::from(rate.fps()), if clock >= 0.0 { 1e-9 } else { 0.0 });
            let q = ((clock * hz) + eps).floor() / hz;
            if !q.is_finite() {
                clock
            } else if q == 0.0 {
                0.0
            } else {
                q
            }
        }
    }
}

impl El {
    /// Draws a single-element [`DotCycle`] grid scaled to this element's box.
    pub fn dot_cycle(mut self, spec: DotCycle) -> Self {
        self.vis.cold_mut().dot_cycle = Some(Box::new(spec));
        self
    }
}
