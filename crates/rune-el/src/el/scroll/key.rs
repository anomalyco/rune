//! Keyboard scrolling configuration: [`KeyScroll`] and [`El::key_scroll`].

use crate::El;

/// How one page step is derived from a scroll viewport's extent along the scrolled axis.
#[derive(Clone, Copy, Debug, PartialEq)]
enum PageStep {
    Fraction(f32),
    Overlap(f32),
}

/// Keyboard scrolling configuration for arrow keys, Space, Page Up/Down, Home/End, and
/// [`Tx::scroll_page`](crate::Tx::scroll_page).
///
/// Fields are private so options can be added without breaking callers.
/// `KeyScroll::default()` (and [`KeyScroll::new`]) matches Rune's default behavior: a `40.0` pt
/// line step, a `0.9` (90%) page fraction, and no glide (`None`, an instant jump).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyScroll {
    line: f32,
    page: PageStep,
    glide: Option<rune_motion::Curve>,
}

impl Default for KeyScroll {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyScroll {
    /// Default arrow-key line step in logical points.
    pub const DEFAULT_LINE: f32 = 40.0;
    /// Default page step as a fraction of the viewport's extent along the scrolled axis.
    pub const DEFAULT_PAGE_FRACTION: f32 = 0.9;

    /// Default keyboard scroll settings: `40.0` pt line, `0.9` page fraction, instant jump.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            line: Self::DEFAULT_LINE,
            page: PageStep::Fraction(Self::DEFAULT_PAGE_FRACTION),
            glide: None,
        }
    }

    /// Sets the arrow-key line step in logical points (default [`Self::DEFAULT_LINE`]).
    ///
    /// Negative or non-finite values are clamped to `0.0` when applied.
    #[inline]
    #[must_use]
    pub const fn line(mut self, points: f32) -> Self {
        self.line = points;
        self
    }

    /// Sets the page step (Space, Page Up/Down, and [`Tx::scroll_page`](crate::Tx::scroll_page))
    /// as a fraction of the viewport's extent along the scrolled axis (default
    /// [`Self::DEFAULT_PAGE_FRACTION`]). Replaces any prior [`Self::page_overlap`].
    #[inline]
    #[must_use]
    pub const fn page_fraction(mut self, fraction: f32) -> Self {
        self.page = PageStep::Fraction(fraction);
        self
    }

    /// Sets the page step (Space, Page Up/Down, and [`Tx::scroll_page`](crate::Tx::scroll_page))
    /// to the viewport's extent minus `points` of retained overlap (clamped to `>= 0.0`).
    /// Replaces any prior [`Self::page_fraction`].
    #[inline]
    #[must_use]
    pub const fn page_overlap(mut self, points: f32) -> Self {
        self.page = PageStep::Overlap(points);
        self
    }

    /// Sets the optional glide curve used for keyboard scrolling and
    /// [`Tx::scroll_page`](crate::Tx::scroll_page).
    ///
    /// `None` (the default) or [`Curve::Instant`](rune_motion::Curve::Instant) jumps immediately.
    /// When set, repeated key presses (such as a held arrow key) accumulate onto the in-flight
    /// glide's target so motion stays continuous. Reduced motion,
    /// [`Tx::instant`](crate::Tx::instant), and settled frames always jump.
    #[inline]
    #[must_use]
    pub const fn glide(mut self, curve: Option<rune_motion::Curve>) -> Self {
        self.glide = curve;
        self
    }

    /// Sanitized arrow-key line step in logical points.
    #[inline]
    #[doc(hidden)]
    pub fn line_points(self) -> f64 {
        if self.line.is_finite() && self.line > 0.0 {
            f64::from(self.line)
        } else {
            0.0
        }
    }

    /// Sanitized page step in logical points for a viewport of `extent` points.
    #[inline]
    #[doc(hidden)]
    pub fn page_points(self, extent: f32) -> f64 {
        if !extent.is_finite() || extent <= 0.0 {
            return 0.0;
        }
        let raw = match self.page {
            PageStep::Fraction(frac) => {
                if frac.is_finite() && frac > 0.0 {
                    f64::from(extent * frac)
                } else {
                    0.0
                }
            }
            PageStep::Overlap(overlap) => {
                let keep = if overlap.is_finite() && overlap > 0.0 {
                    f64::from(overlap)
                } else {
                    0.0
                };
                f64::from(extent) - keep
            }
        };
        if raw.is_finite() && raw > 0.0 { raw } else { 0.0 }
    }

    /// Configured glide curve, if any.
    #[inline]
    #[doc(hidden)]
    pub const fn glide_curve(self) -> Option<rune_motion::Curve> {
        self.glide
    }
}

impl El {
    /// Overrides the app's default [`KeyScroll`] settings (arrow-key line step, page step, and
    /// optional glide curve) for this scroll viewport.
    #[inline]
    pub fn key_scroll(mut self, spec: KeyScroll) -> Self {
        self.set_key_scroll_inner(spec);
        self
    }

    #[inline(never)]
    fn set_key_scroll_inner(&mut self, spec: KeyScroll) {
        self.cold_mut().key_scroll = Some(spec);
    }
}
